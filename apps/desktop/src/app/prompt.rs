//! Text prompts for tabs, panes, workspaces and file operations.
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    notification::Notification,
    radio::{Radio, RadioGroup},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{DeckApp, Overlay, PaneItem, next_numbered_title};
use crate::file_ops::{
    FileUndo, FileUndoKind, base_name, join_rel, parent_of, validate_component, validate_rel_path,
};
use crate::i18n::{tr, tr_args};

/// What a new-tab prompt creates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NewTabKind {
    #[default]
    Terminal,
    Chat,
}

/// What a text prompt will do with the typed value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PromptKind {
    NewTab { kind: NewTabKind },
    NewFile { ws: String, dir: String },
    NewDir { ws: String, dir: String },
    RenameFile { ws: String, from: String },
    RenameTab { tab_id: String },
    RenamePane { pane_id: String },
    RenameWorkspace { id: String },
    NewGroup { member: Option<String> },
    RenameGroup { id: String },
}

/// One open text prompt (new name, destination, group name, …). The input is
/// a gpui-kit `InputState`; the shell validates and runs the action.
pub(super) struct PromptState {
    pub(super) title: SharedString,
    kind: PromptKind,
    pub(super) input: Entity<InputState>,
    error: Option<SharedString>,
}

impl DeckApp {
    pub(super) fn open_prompt(
        &mut self,
        kind: PromptKind,
        title: impl Into<SharedString>,
        hint: impl Into<SharedString>,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title: SharedString = title.into();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
            state.focus(window, cx);
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.confirm_prompt(window, cx);
                }
            },
        );
        self.prompt = Some(PromptState {
            title,
            kind,
            input,
            error: None,
        });
        self._prompt_sub = Some(sub);
        self.drop_palette();
        self.settings.open = false;
        self.workspace_picker = None;
        self.dismiss_ssh(cx);
        self.show_overlay(Overlay::Prompt, window, cx);
        let input = self.prompt.as_ref().map(|prompt| prompt.input.clone());
        window.defer(cx, move |window, cx| {
            if let Some(input) = input.clone() {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        });
        cx.notify();
    }

    fn prompt_error(&mut self, error: impl Into<SharedString>) {
        if let Some(prompt) = &mut self.prompt {
            prompt.error = Some(error.into());
        }
    }

    fn close_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt = None;
        self._prompt_sub = None;
        if self.shell_overlay == Some(Overlay::Prompt) {
            self.shell_overlay = None;
            window.close_dialog(cx);
        }
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn create_path_prompt(
        &mut self,
        ws: String,
        dir: String,
        raw: &str,
        is_dir: bool,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel = match validate_rel_path(raw, remote) {
            Ok(rel) => rel,
            Err(error) => {
                self.prompt_error(error);
                return;
            }
        };
        let Some(backend) = self.workspace_backend(&ws) else {
            self.prompt_error(tr("工作区还没有文件后端"));
            return;
        };
        let path = join_rel(&dir, &rel);
        let reload = dir;
        self.close_prompt(window, cx);
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let result = if is_dir {
                backend.create_dir(&path).resolve().await
            } else {
                backend.create_file(&path).resolve().await
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        this.push_undo(
                            &ws,
                            FileUndo {
                                kind: FileUndoKind::Created { path: path.clone() },
                                label: tr_args(
                                    "新建 {name}",
                                    &[("name", base_name(&path).to_string())],
                                ),
                            },
                        );
                        if is_dir {
                            this.reload_dir(&ws, &reload, window, cx);
                        } else {
                            this.reload_dir_and_reveal_file(&ws, &reload, &path, window, cx);
                        }
                        this.refresh_git(cx);
                        cx.notify();
                    }
                    Err(error) => window.push_notification(
                        Notification::error(tr_args(
                            "新建失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    fn confirm_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = &self.prompt else {
            return;
        };
        let raw = prompt.input.read(cx).value().trim().to_string();
        let kind = prompt.kind.clone();
        let remote = match &kind {
            PromptKind::NewFile { ws, .. }
            | PromptKind::NewDir { ws, .. }
            | PromptKind::RenameFile { ws, .. } => self.workspace_is_remote(ws),
            _ => false,
        };
        match kind {
            PromptKind::NewTab { kind } => {
                let title = if raw.is_empty() {
                    self.current_space()
                        .map(|space| {
                            next_numbered_title(
                                space.layout.tabs.iter().map(|tab| tab.title.as_str()),
                            )
                        })
                        .unwrap_or_else(|| "1".to_string())
                } else {
                    raw
                };
                self.close_prompt(window, cx);
                match kind {
                    NewTabKind::Terminal => self.create_terminal_tab(Some(title), window, cx),
                    NewTabKind::Chat => {
                        self.new_chat(None, Some(title), window, cx);
                    }
                }
            }
            PromptKind::RenameTab { tab_id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                let Some(space) = self.current_space_mut() else {
                    self.prompt_error(tr("重命名失败"));
                    return;
                };
                if !space.layout.rename_tab(&tab_id, raw) {
                    self.prompt_error(tr("重命名失败"));
                    return;
                }
                self.persist_layouts(cx);
                self.close_prompt(window, cx);
            }
            PromptKind::RenamePane { pane_id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                let deferred_renamed = self
                    .current_space_mut()
                    .and_then(|space| space.deferred_remote_terminals.get_mut(&pane_id))
                    .is_some_and(|record| {
                        record.title = raw.to_string();
                        true
                    });
                if deferred_renamed {
                    self.persist_layouts(cx);
                    self.close_prompt(window, cx);
                    cx.notify();
                    return;
                }
                let terminal = self
                    .current_space()
                    .and_then(|space| space.panes.get(&pane_id))
                    .and_then(PaneItem::terminal)
                    .cloned();
                let Some(terminal) = terminal else {
                    self.prompt_error(tr("重命名失败"));
                    return;
                };
                terminal.update(cx, |terminal, cx| terminal.rename(raw, cx));
                self.persist_layouts(cx);
                self.close_prompt(window, cx);
            }
            PromptKind::RenameWorkspace { id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                if !self.host.workspaces.rename(&id, raw.clone()) {
                    self.prompt_error(tr("重命名失败"));
                    return;
                }
                if let Some(tree) = self.host.tree.as_mut() {
                    tree.rename(&id, raw);
                }
                self.save_workspaces();
                self.close_prompt(window, cx);
                self.refresh_tool_panels(cx);
            }
            PromptKind::NewGroup { member } => {
                let name = if raw.is_empty() {
                    tr("新分组").to_string()
                } else {
                    raw.clone()
                };
                let group = self.host.workspaces.create_group(name);
                if let Some(member) = member {
                    self.host.workspaces
                        .move_workspace_into_group(&member, &group.id);
                }
                self.save_workspaces();
                self.close_prompt(window, cx);
                self.refresh_tool_panels(cx);
            }
            PromptKind::RenameGroup { id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                if !self.host.workspaces.rename_group(&id, raw) {
                    self.prompt_error(tr("重命名失败"));
                    return;
                }
                self.save_workspaces();
                self.close_prompt(window, cx);
                self.refresh_tool_panels(cx);
            }
            PromptKind::NewFile { ws, dir } => {
                self.create_path_prompt(ws, dir, raw.as_str(), false, remote, window, cx);
            }
            PromptKind::NewDir { ws, dir } => {
                self.create_path_prompt(ws, dir, raw.as_str(), true, remote, window, cx);
            }
            PromptKind::RenameFile { ws, from } => {
                let parent = parent_of(&from).to_string();
                if let Err(error) = validate_component(&raw, remote) {
                    self.prompt_error(error);
                    return;
                }
                let to = join_rel(&parent, &raw);
                if to == from {
                    self.close_prompt(window, cx);
                    return;
                }
                let Some(backend) = self.workspace_backend(&ws) else {
                    self.prompt_error(tr("工作区还没有文件后端"));
                    return;
                };
                self.close_prompt(window, cx);
                let host_generation = self.host_generation;
                cx.spawn_in(window, async move |this, cx| {
                    let result = backend.rename(&from, &to).resolve().await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.host_generation != host_generation {
                            return;
                        }
                        match result {
                            Ok(()) => {
                                if let Some(space) = this.host.spaces.get_mut(&ws) {
                                    space.files.rename_prefix(&from, &to);
                                }
                                this.retarget_editors(&ws, &from, &to, cx);
                                this.push_undo(
                                    &ws,
                                    FileUndo {
                                        kind: FileUndoKind::Rename {
                                            from: from.clone(),
                                            to: to.clone(),
                                        },
                                        label: tr_args(
                                            "重命名 {name}",
                                            &[("name", base_name(&to).to_string())],
                                        ),
                                    },
                                );
                                this.reload_dir(&ws, &parent, window, cx);
                                if parent_of(&to) != parent.as_str() {
                                    this.reload_dir(&ws, parent_of(&to), window, cx);
                                }
                                this.refresh_git(cx);
                                cx.notify();
                            }
                            Err(error) => window.push_notification(
                                Notification::error(tr_args(
                                    "重命名失败：{error}",
                                    &[("error", error.to_string())],
                                )),
                                cx,
                            ),
                        }
                    });
                })
                .detach();
            }
        }
    }

    pub(super) fn prompt_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let danger = cx.theme().danger;
        let Some(prompt) = &self.prompt else {
            return div().into_any_element();
        };
        let input = prompt.input.clone();
        let error = prompt.error.clone();
        let new_tab_kind = match &prompt.kind {
            PromptKind::NewTab { kind } => Some(*kind),
            _ => None,
        };
        v_flex()
            .id("v1-prompt-card")
            .occlude()
            .w_full()
            .gap_3()
            .pt_4()
            .children(new_tab_kind.map(|kind| {
                let theme = cx.theme();
                let choice = |id: &'static str, value, icon: IconName, label: String| {
                    let active = kind == value;
                    Radio::new(id)
                        .accessibility_label(label.clone())
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .py_3()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(if active { theme.primary } else { theme.border })
                        .bg(if active {
                            theme.primary.opacity(0.09)
                        } else {
                            theme.background
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Icon::new(icon).small().text_color(if active {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                }))
                                .child(Label::new(label).text_sm().font_medium()),
                        )
                };
                RadioGroup::horizontal("v1-new-tab-kind")
                    .selected_index(Some(if kind == NewTabKind::Chat { 1 } else { 0 }))
                    .w_full()
                    .gap_2()
                    .child(choice(
                        "v1-new-tab-kind-terminal",
                        NewTabKind::Terminal,
                        IconName::SquareTerminal,
                        tr("终端"),
                    ))
                    .child(choice(
                        "v1-new-tab-kind-chat",
                        NewTabKind::Chat,
                        IconName::Bot,
                        tr("Agent 对话"),
                    ))
                    .on_click(cx.listener(|this, index: &usize, _window, cx| {
                        if let Some(prompt) = &mut this.prompt
                            && let PromptKind::NewTab { kind } = &mut prompt.kind
                        {
                            *kind = if *index == 1 {
                                NewTabKind::Chat
                            } else {
                                NewTabKind::Terminal
                            };
                            cx.notify();
                        }
                    }))
            }))
            .when(new_tab_kind.is_some(), |card| {
                card.child(
                    Label::new(tr("标签名称"))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .child(Input::new(&input))
            .children(error.map(|error| Label::new(error).text_xs().text_color(danger)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("v1-prompt-cancel").label(tr("取消")).on_click(
                            cx.listener(|this, _, window, cx| this.close_prompt(window, cx)),
                        ),
                    )
                    .child(
                        Button::new("v1-prompt-confirm")
                            .primary()
                            .label(match new_tab_kind {
                                Some(NewTabKind::Terminal) => tr("新建终端"),
                                Some(NewTabKind::Chat) => tr("新建 Agent 对话"),
                                None => tr("确定"),
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_prompt(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}
