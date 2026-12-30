//! Window, tab and pane close decisions. Keep pending saves tied to the editor entity.
use cob_layout::TabLayout;
use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    label::Label,
    notification::Notification,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::path::PathBuf;

use super::{DeckApp, PaneItem, PaneKind};
use crate::editor::{EditorPane, SaveOutcome};
use crate::i18n::{tr, tr_args};
use crate::server_session::ServerSessionKey;
use crate::window_close::{window_close_body, window_close_confirm_label, window_close_title};

#[derive(Default)]
pub(super) struct State {
    /// An editor save started by the close dialog; the tab closes when the
    /// save lands, and stays open when it fails.
    pending_close: Option<Entity<EditorPane>>,
    /// The native window close was blocked while the unsaved-buffer
    /// confirmation is open.
    pending_window_close: bool,
    /// Downloaded installer waiting for unsaved changes to be resolved.
    pending_install: Option<PathBuf>,
}

impl State {
    /// Only the editor that initiated a save can consume its pending close.
    pub(super) fn finish_save(&mut self, editor: &Entity<EditorPane>) -> bool {
        self.pending_close
            .take_if(|pending| pending.entity_id() == editor.entity_id())
            .is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CloseRisk {
    dirty_files: usize,
    running_terminals: usize,
    running_chats: usize,
    open_chats: usize,
}

impl CloseRisk {
    fn requires_confirmation(self) -> bool {
        self.dirty_files > 0 || self.running() || self.open_chats > 0
    }

    fn running(self) -> bool {
        self.running_terminals > 0 || self.running_chats > 0
    }

    fn add(self, other: Self) -> Self {
        Self {
            dirty_files: self.dirty_files + other.dirty_files,
            running_terminals: self.running_terminals + other.running_terminals,
            running_chats: self.running_chats + other.running_chats,
            open_chats: self.open_chats + other.open_chats,
        }
    }
}

#[derive(Clone)]
enum CloseTarget {
    Pane(String),
    Tabs(Vec<String>),
}

fn close_running_message(target: &CloseTarget, risk: CloseRisk) -> String {
    if risk.running_chats > 0 || risk.open_chats > 0 {
        if matches!(target, CloseTarget::Pane(_)) {
            return if risk.running_chats > 0 {
                tr("Agent 仍在处理任务。关闭此窗格会中断当前对话。")
            } else {
                tr("关闭此窗格会结束当前 Agent 对话。")
            };
        }
        let mut warnings = Vec::new();
        if risk.running_chats > 0 {
            warnings.push(tr_args(
                "关闭标签页会中断 {count} 个正在处理任务的 Agent 对话。",
                &[("count", risk.running_chats.to_string())],
            ));
        }
        if risk.open_chats > 0 {
            warnings.push(tr_args(
                "关闭标签页会结束 {count} 个 Agent 对话。",
                &[("count", risk.open_chats.to_string())],
            ));
        }
        if risk.running_terminals > 0 {
            warnings.push(tr_args(
                "还会终止 {count} 个终端中的程序。",
                &[("count", risk.running_terminals.to_string())],
            ));
        }
        if risk.dirty_files > 0 {
            warnings.push(tr_args(
                "还会丢弃 {count} 个文件中未保存的修改。",
                &[("count", risk.dirty_files.to_string())],
            ));
        }
        return warnings.join("\n");
    }
    match target {
        CloseTarget::Pane(_) => {
            tr("当前终端窗格中仍有程序正在运行。关闭窗格会终止该程序及其子进程。")
        }
        CloseTarget::Tabs(_) if risk.dirty_files > 0 => tr_args(
            "有 {files} 个文件未保存，{terminals} 个终端仍在运行。关闭标签页会丢弃修改并终止正在运行的程序。",
            &[
                ("files", risk.dirty_files.to_string()),
                ("terminals", risk.running_terminals.to_string()),
            ],
        ),
        CloseTarget::Tabs(_) => tr_args(
            "有 {terminals} 个终端窗格仍在运行程序。关闭标签页会终止这些程序及其子进程。",
            &[("terminals", risk.running_terminals.to_string())],
        ),
    }
}

impl PaneItem {
    fn close_risk(&self, cx: &App) -> CloseRisk {
        CloseRisk {
            dirty_files: usize::from(self.is_dirty(cx)),
            running_terminals: usize::from(
                self.terminal()
                    .is_some_and(|terminal| terminal.read(cx).has_running_process()),
            ),
            running_chats: usize::from(self.chat().is_some_and(|chat| chat.read(cx).running())),
            open_chats: usize::from(self.chat().is_some_and(|chat| {
                let chat = chat.read(cx);
                !chat.running() && chat.has_conversation()
            })),
        }
    }
}

impl DeckApp {
    /// Keep the native close button from closing the window behind the user's
    /// back. Every close asks first; the dialog also lists dirty editors and
    /// running terminals in any workspace or host owned by this window so the
    /// user knows what will be discarded or terminated.
    pub(super) fn install_close_guard(&self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| {
                // The startup shell has not activated any panes yet.
                if this.startup_remote.is_some() {
                    return true;
                }
                // The native close callback can fire again while the
                // confirmation is open. Keep the window open until the user
                // chooses a button.
                if this.close_guard.pending_window_close {
                    return false;
                }
                // Never stack this confirmation over another modal decision.
                // Closing again after that modal is gone will retry.
                if window.has_active_dialog(cx) {
                    return false;
                }
                let titles = this.dirty_editor_titles(cx);
                let risk = this.window_close_risk(cx);
                this.close_guard.pending_window_close = true;
                let view = cx.entity().downgrade();
                window.defer(cx, move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.confirm_window_close(titles, risk, window, cx);
                    });
                });
                cx.notify();
                false
            })
            .unwrap_or(true)
        });
    }

    fn window_close_risk(&self, cx: &App) -> CloseRisk {
        self.host.spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .map(|pane| pane.close_risk(cx))
            .fold(CloseRisk::default(), CloseRisk::add)
    }

    fn dirty_editor_titles(&self, cx: &App) -> Vec<SharedString> {
        let mut titles = Vec::new();
        for space in self.host.spaces.values() {
            titles.extend(
                space
                    .panes
                    .values()
                    .filter_map(|pane| pane.editor(cx))
                    .filter(|editor| editor.read(cx).is_dirty())
                    .map(|editor| editor.read(cx).title()),
            );
        }
        for slot in self.hosts.values() {
            for space in slot.state.spaces.values() {
                titles.extend(
                    space
                        .panes
                        .values()
                        .filter_map(|pane| pane.editor(cx))
                        .filter(|editor| editor.read(cx).is_dirty())
                        .map(|editor| editor.read(cx).title()),
                );
            }
        }
        titles
    }

    fn confirm_window_close(
        &mut self,
        titles: Vec<SharedString>,
        risk: CloseRisk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = window_close_body(
            &titles,
            risk.running_terminals,
            risk.running_chats,
            risk.open_chats,
        );
        let title = window_close_title(
            &titles,
            risk.running_terminals,
            risk.running_chats,
            risk.open_chats,
        );
        let installing = self.close_guard.pending_install.is_some();
        let confirm =
            window_close_confirm_label(&titles, risk.running() || risk.open_chats > 0, installing);
        let last_window = cx.windows().len() <= 1;
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let view = view.clone();
            let cancel = view.clone();
            let discard = view.clone();
            let dialog = dialog.title(title.clone()).w(px(520.0));
            let dialog = if body.is_empty() {
                dialog
            } else {
                dialog.child(Label::new(body.clone()).text_sm())
            };
            dialog
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-window-close-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    let _ = cancel.update(cx, |this, cx| {
                                        this.clear_pending_window_close(cx);
                                    });
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-window-close-discard")
                                .danger()
                                .label(confirm.clone())
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let pending_install = discard
                                        .update(cx, |this, _| {
                                            this.close_guard.pending_window_close = false;
                                            this.close_guard.pending_install.take()
                                        })
                                        .ok()
                                        .flatten();
                                    if let Some(path) = pending_install {
                                        let _ = discard.update(cx, |this, cx| {
                                            this.launch_downloaded_update(path, window, cx);
                                        });
                                    } else {
                                        let _ = discard.update(cx, |this, cx| {
                                            this.kill_all_sessions(cx);
                                            let writes = this.finish_local_writes();
                                            cx.spawn_in(window, async move |this, cx| {
                                                writes.await;
                                                let _ = this.update_in(cx, |_, window, cx| {
                                                    window.remove_window();
                                                    if last_window {
                                                        cx.quit();
                                                    }
                                                });
                                            })
                                            .detach();
                                        });
                                    }
                                }),
                        ),
                )
                .on_close(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.clear_pending_window_close(cx);
                    });
                })
        });
    }

    /// Release the native-close guard after the confirmation is dismissed so
    /// the next close request opens a fresh dialog instead of being ignored.
    fn clear_pending_window_close(&mut self, cx: &mut Context<Self>) {
        if self.close_guard.pending_window_close {
            self.close_guard.pending_window_close = false;
            self.close_guard.pending_install = None;
            cx.notify();
        }
    }

    pub(super) fn install_downloaded_update(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let titles = self.dirty_editor_titles(cx);
        if titles.is_empty() {
            self.launch_downloaded_update(path, window, cx);
            return;
        }
        let risk = self.window_close_risk(cx);

        self.close_guard.pending_install = Some(path);
        self.close_guard.pending_window_close = true;
        window.close_dialog(cx);
        let view = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.confirm_window_close(titles, risk, window, cx);
            });
        });
    }

    fn launch_downloaded_update(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_guard.pending_install = None;
        self.close_guard.pending_window_close = false;
        match crate::platform::launch_file(&path) {
            Ok(()) => {
                self.kill_all_sessions(cx);
                cx.quit();
            }
            Err(error) => {
                log::warn!("launch update installer {}: {error}", path.display());
                window.push_notification(Notification::error(tr("无法启动更新安装程序")), cx);
                cx.notify();
            }
        }
    }

    fn close_risk_for_tabs(&self, tab_ids: &[String], cx: &App) -> CloseRisk {
        let Some(space) = self.current_space() else {
            return CloseRisk::default();
        };
        space
            .layout
            .tabs
            .iter()
            .filter(|tab| tab_ids.contains(&tab.id))
            .flat_map(|tab| tab.leaves())
            .filter_map(|pane_id| space.panes.get(pane_id))
            .fold(CloseRisk::default(), |risk, pane| {
                risk.add(pane.close_risk(cx))
            })
    }

    /// Close a tab, refusing to drop unsaved edits or terminate running work
    /// without an explicit choice.
    pub(super) fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .map(|tab| tab.id.clone())
        else {
            return;
        };
        let risk = self.close_risk_for_tabs(std::slice::from_ref(&tab_id), cx);
        if risk.running() || risk.open_chats > 0 {
            // A split tab can contain both a running terminal and an editor
            // with unsaved changes. One dialog must disclose both risks.
            if !window.has_active_dialog(cx) {
                self.confirm_close_running(CloseTarget::Tabs(vec![tab_id]), risk, window, cx);
            }
            return;
        }

        let editor = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .and_then(|tab| {
                tab.leaves().into_iter().find_map(|pane_id| {
                    self.current_space()?
                        .panes
                        .get(pane_id)?
                        .editor(cx)
                        .filter(|editor| editor.read(cx).is_dirty())
                        .cloned()
                })
            });
        if let Some(editor) = editor {
            // A second close command while the dialog is open must not stack
            // another dialog on top of the same decision.
            if !window.has_active_dialog(cx) {
                self.confirm_close_dirty(editor, window, cx);
            }
            return;
        }
        self.close_tab_now(index, window, cx);
    }

    /// Remove the tab at `index` without asking. Only call after the dirty
    /// guard in [`Self::close_tab`] or an explicit discard.
    fn close_tab_now(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .map(|tab| tab.id.clone())
        else {
            return;
        };
        self.close_tabs_now(&[tab_id], window, cx);
    }

    fn close_tabs(&mut self, tab_ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if tab_ids.is_empty() {
            return;
        }
        let risk = self.close_risk_for_tabs(&tab_ids, cx);
        if !risk.requires_confirmation() {
            self.close_tabs_now(&tab_ids, window, cx);
            return;
        }
        if risk.running() || risk.open_chats > 0 {
            if !window.has_active_dialog(cx) {
                self.confirm_close_running(CloseTarget::Tabs(tab_ids), risk, window, cx);
            }
            return;
        }
        if risk.dirty_files > 0 {
            if !window.has_active_dialog(cx) {
                self.confirm_close_tabs(tab_ids, risk.dirty_files, window, cx);
            }
            return;
        }
    }

    fn confirm_close_tabs(
        &mut self,
        tab_ids: Vec<String>,
        dirty_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let discard = this.clone();
            let close_ids = tab_ids.clone();
            dialog
                .title(tr("未保存的更改"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "选中的标签中有 {count} 个文件未保存。关闭这些标签会丢弃这些修改。",
                        &[("count", dirty_count.to_string())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-tabs-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-tabs-discard")
                                .danger()
                                .label(tr("不保存并关闭"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let close_ids = close_ids.clone();
                                    let _ = discard.update(cx, |this, cx| {
                                        this.close_tabs_now(&close_ids, window, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    fn confirm_close_running(
        &mut self,
        target: CloseTarget,
        risk: CloseRisk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = close_running_message(&target, risk);
        let title = if risk.running_chats > 0 {
            tr("Agent 正在运行")
        } else if risk.open_chats > 0 {
            tr("关闭对话")
        } else {
            tr("终端仍在运行")
        };
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let close = this.clone();
            let action_target = target.clone();
            dialog
                .title(title.clone())
                .w(px(480.0))
                .child(Label::new(body.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-running-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-running-confirm")
                                .danger()
                                .label(tr("仍要关闭"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let target = action_target.clone();
                                    let _ = close.update(cx, |this, cx| match target {
                                        CloseTarget::Pane(pane_id) => {
                                            this.close_pane_now(&pane_id, window, cx);
                                        }
                                        CloseTarget::Tabs(tab_ids) => {
                                            this.close_tabs_now(&tab_ids, window, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    pub(super) fn close_tabs_left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(active_id) = space.layout.active().map(|tab| tab.id.as_str()) else {
            return;
        };
        let Some(index) = space.layout.tabs.iter().position(|tab| tab.id == active_id) else {
            return;
        };
        let tab_ids = space.layout.tabs[..index]
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
        self.close_tabs(tab_ids, window, cx);
    }

    pub(super) fn close_tabs_right(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(active_id) = space.layout.active().map(|tab| tab.id.as_str()) else {
            return;
        };
        let Some(index) = space.layout.tabs.iter().position(|tab| tab.id == active_id) else {
            return;
        };
        let tab_ids = space.layout.tabs[index + 1..]
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
        self.close_tabs(tab_ids, window, cx);
    }

    pub(super) fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let tab_ids = space.layout.tabs.iter().map(|tab| tab.id.clone()).collect();
        self.close_tabs(tab_ids, window, cx);
    }

    pub(super) fn close_tabs_now(
        &mut self,
        tab_ids: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.host.active_ws.clone();
        let registry = self.host.server_sessions.clone();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let mut removed_tabs = Vec::new();
        let mut deferred_ids = Vec::new();
        for tab_id in tab_ids {
            space.clear_preview_tab(tab_id);
            let Some(removed) = space.layout.remove_tab(tab_id) else {
                continue;
            };
            removed_tabs.push(tab_id.clone());
            for pane_id in removed.leaves() {
                if let Some(PaneItem {
                    kind: PaneKind::Terminal(terminal),
                    ..
                }) = space.panes.remove(pane_id)
                {
                    terminal.update(cx, |terminal, cx| {
                        if terminal.is_server_session() {
                            terminal.close_server_session(cx);
                        }
                        terminal.kill(cx);
                    });
                }
                registry.remove(&ServerSessionKey {
                    workspace_id: workspace_id.clone(),
                    pane_id: pane_id.to_string(),
                });
                if let Some(pending) = space.pending_remote_panes.remove(pane_id)
                    && let Some(identity) = pending.record().server_session.as_ref()
                {
                    deferred_ids.push(identity.session_id.clone());
                }
                if let Some(record) = space.deferred_remote_terminals.remove(pane_id)
                    && let Some(identity) = record.server_session.as_ref()
                {
                    deferred_ids.push(identity.session_id.clone());
                }
            }
        }
        if removed_tabs.is_empty() {
            return;
        }
        self.close_server_sessions_by_id(deferred_ids);
        for tab_id in &removed_tabs {
            self.drop_pane_dock(&host_id, &workspace_id, tab_id);
        }
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Close one sidebar session after an explicit confirmation dialog.
    /// Confirming ends a server-backed session with `session.close`; closing
    /// the window or a workspace only detaches it.
    pub(super) fn close_session_pane(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
        else {
            return;
        };
        let Some(terminal) = pane.terminal().cloned() else {
            self.close_pane(pane_id, window, cx);
            return;
        };
        let title = terminal.read(cx).title().to_string();
        let server = terminal.read(cx).is_server_session();
        let risk = pane.close_risk(cx);
        if window.has_active_dialog(cx) {
            return;
        }
        let body = if server {
            tr_args(
                "结束远端会话「{title}」？其中的程序和 Agent 会被终止，无法恢复。",
                &[("title", title)],
            )
        } else if risk.running_terminals > 0 {
            tr_args(
                "关闭会话「{title}」？其中仍有程序正在运行，会被终止。",
                &[("title", title)],
            )
        } else {
            tr_args("关闭会话「{title}」？", &[("title", title)])
        };
        let this = cx.entity().downgrade();
        let target = pane_id.to_string();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let this = this.clone();
            let target = target.clone();
            dialog
                .title(tr("关闭会话"))
                .w(px(460.0))
                .child(Label::new(body.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-session-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-session-confirm")
                                .danger()
                                .label(tr("结束会话"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let this = this.clone();
                                    let target = target.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.close_pane_now(&target, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    pub(super) fn close_pane(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let risk = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .map(|pane| pane.close_risk(cx))
            .unwrap_or_default();
        if risk.running() || risk.open_chats > 0 {
            if !window.has_active_dialog(cx) {
                self.confirm_close_running(
                    CloseTarget::Pane(pane_id.to_string()),
                    risk,
                    window,
                    cx,
                );
            }
            return;
        }

        let dirty_editor = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(|pane| pane.editor(cx))
            .filter(|editor| editor.read(cx).is_dirty())
            .cloned();
        if let Some(editor) = dirty_editor {
            if !window.has_active_dialog(cx) {
                self.confirm_close_dirty(editor, window, cx);
            }
            return;
        }
        self.close_pane_now(pane_id, window, cx);
    }

    pub(super) fn close_pane_now(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.host.active_ws.clone();
        let registry = self.host.server_sessions.clone();
        let mut deferred_ids = Vec::new();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(tab_id) = space.layout.pane_tab(pane_id).map(|tab| tab.id.clone()) else {
            return;
        };
        space.layout.remove_pane(&tab_id, pane_id);
        if let Some(PaneItem {
            kind: PaneKind::Terminal(terminal),
            ..
        }) = space.panes.remove(pane_id)
        {
            terminal.update(cx, |terminal, cx| {
                if terminal.is_server_session() {
                    terminal.close_server_session(cx);
                }
                terminal.kill(cx);
            });
        }
        registry.remove(&ServerSessionKey {
            workspace_id: workspace_id.clone(),
            pane_id: pane_id.to_string(),
        });
        if let Some(pending) = space.pending_remote_panes.remove(pane_id)
            && let Some(identity) = pending.record().server_session.as_ref()
        {
            deferred_ids.push(identity.session_id.clone());
        }
        if let Some(record) = space.deferred_remote_terminals.remove(pane_id)
            && let Some(identity) = record.server_session.as_ref()
        {
            deferred_ids.push(identity.session_id.clone());
        }
        if space.layout.tab(&tab_id).is_some_and(TabLayout::is_empty) {
            space.layout.remove_tab(&tab_id);
            space.clear_preview_tab(&tab_id);
        }
        self.close_server_sessions_by_id(deferred_ids);
        // Drop the cached Dock even when the tab survives: its panels hold
        // strong references to the pane entities just removed.
        self.drop_pane_dock(&host_id, &workspace_id, &tab_id);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Close every editor and diff pane in the active workspace while keeping
    /// terminal panes, including terminals that share a split with a file.
    pub(super) fn close_all_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let has_files = space.layout.tabs.iter().any(|tab| {
            tab.leaves().into_iter().any(|pane_id| {
                space.panes.get(pane_id).is_some_and(PaneItem::is_file)
                    || space.pending_remote_panes.contains_key(pane_id)
            })
        });
        if !has_files {
            return;
        }
        let dirty_count = space
            .panes
            .values()
            .filter_map(|pane| pane.editor(cx))
            .filter(|editor| editor.read(cx).is_dirty())
            .count();
        if dirty_count > 0 {
            if !window.has_active_dialog(cx) {
                self.confirm_close_all_files(dirty_count, window, cx);
            }
            return;
        }
        self.close_all_files_now(window, cx);
    }

    fn confirm_close_all_files(
        &mut self,
        dirty_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let discard = this.clone();
            dialog
                .title(tr("未保存的更改"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "已打开的 {count} 个文件有未保存的更改。关闭所有文件会丢弃这些修改。",
                        &[("count", dirty_count.to_string())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-all-files-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-all-files-discard")
                                .danger()
                                .label(tr("不保存并关闭全部"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = discard.update(cx, |this, cx| {
                                        this.close_all_files_now(window, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    fn close_all_files_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.host.active_ws.clone();
        let affected_tabs = {
            let Some(space) = self.current_space_mut() else {
                return;
            };
            let targets: Vec<(String, Vec<String>)> = space
                .layout
                .tabs
                .iter()
                .filter_map(|tab| {
                    let file_panes = tab
                        .leaves()
                        .into_iter()
                        .filter(|pane_id| {
                            space.panes.get(*pane_id).is_some_and(PaneItem::is_file)
                                || space.pending_remote_panes.contains_key(*pane_id)
                        })
                        .map(str::to_string)
                        .collect::<Vec<_>>();
                    (!file_panes.is_empty()).then(|| (tab.id.clone(), file_panes))
                })
                .collect();
            if targets.is_empty() {
                return;
            }
            let mut affected = Vec::new();
            for (tab_id, pane_ids) in targets {
                for pane_id in pane_ids {
                    space.layout.remove_pane(&tab_id, &pane_id);
                    space.panes.remove(&pane_id);
                    space.pending_remote_panes.remove(&pane_id);
                }
                if space.layout.tab(&tab_id).is_some_and(TabLayout::is_empty) {
                    space.layout.remove_tab(&tab_id);
                    space.clear_preview_tab(&tab_id);
                }
                affected.push(tab_id);
            }
            affected
        };
        for tab_id in &affected_tabs {
            self.drop_pane_dock(&host_id, &workspace_id, tab_id);
        }
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Close the tab that shows `editor`, identified by entity rather than
    /// index so a dialog cannot close a different tab after a reorder.
    pub(super) fn close_editor_tab(
        &mut self,
        editor: &Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane_id) = self.current_space().and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.editor(cx)
                    .is_some_and(|open| open.entity_id() == editor.entity_id())
                    .then(|| pane_id.clone())
            })
        }) else {
            return;
        };
        self.close_pane_now(&pane_id, window, cx);
    }

    /// Ask before closing a tab with unsaved edits. Cancel keeps the buffer,
    /// Discard closes without writing, Save writes first and closes only when
    /// the write succeeds.
    fn confirm_close_dirty(
        &mut self,
        editor: Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let title = editor.read(cx).title();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let discard = this.clone();
            let save = this.clone();
            let discard_editor = editor.clone();
            let save_editor = editor.clone();
            let title = title.clone();
            dialog
                .title(tr("未保存的更改"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "「{title}」有未保存的更改。",
                        &[("title", title.to_string())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(Button::new("v1-close-cancel").label(tr("取消")).on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                            },
                        ))
                        .child(
                            Button::new("v1-close-discard")
                                .danger()
                                .label(tr("不保存"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = discard.update(cx, |this, cx| {
                                        this.close_editor_tab(&discard_editor, window, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("v1-close-save")
                                .primary()
                                .label(tr("保存"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = save.update(cx, |this, cx| {
                                        let outcome = save_editor
                                            .update(cx, |pane, cx| pane.save(window, cx, false));
                                        match outcome {
                                            SaveOutcome::Saved => {
                                                this.close_editor_tab(&save_editor, window, cx);
                                            }
                                            SaveOutcome::Pending => {
                                                // Close when the remote write
                                                // reports back; a failure keeps
                                                // the tab open with its banner.
                                                this.close_guard.pending_close =
                                                    Some(save_editor.clone());
                                            }
                                            SaveOutcome::Failed => {
                                                this.refresh_git(cx);
                                            }
                                        }
                                    });
                                }),
                        ),
                )
        });
    }
}

#[cfg(test)]
mod close_guard_tests {
    use super::{CloseRisk, CloseTarget, close_running_message};
    use crate::i18n::{tr, tr_args};

    #[test]
    fn idle_chat_conversations_ask_before_closing() {
        let risk = CloseRisk {
            open_chats: 1,
            ..Default::default()
        };
        assert!(risk.requires_confirmation());
        assert!(!risk.running());
        assert_eq!(
            close_running_message(&CloseTarget::Pane("p".into()), risk),
            tr("关闭此窗格会结束当前 Agent 对话。")
        );
        assert_eq!(
            close_running_message(&CloseTarget::Tabs(vec!["t".into()]), risk),
            tr_args(
                "关闭标签页会结束 {count} 个 Agent 对话。",
                &[("count", "1".into())]
            )
        );
    }

    #[test]
    fn close_confirmation_covers_unsaved_files_and_running_terminals() {
        assert!(!CloseRisk::default().requires_confirmation());
        assert!(
            CloseRisk {
                dirty_files: 1,
                ..Default::default()
            }
            .requires_confirmation()
        );
        assert!(
            CloseRisk {
                running_terminals: 1,
                ..Default::default()
            }
            .requires_confirmation()
        );
        assert!(
            CloseRisk {
                running_chats: 1,
                ..Default::default()
            }
            .requires_confirmation()
        );
        assert!(
            CloseRisk {
                open_chats: 1,
                ..Default::default()
            }
            .requires_confirmation()
        );
    }
}
