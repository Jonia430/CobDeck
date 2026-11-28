//! Context menu and rename state.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

/// Width and estimated height of a context menu, used both to clamp the
/// anchor inside the window and to size the panel itself.
fn context_menu_size(target: &ContextMenuTarget, editor_count: usize) -> (f32, f32) {
    match target {
        // The Files menu now grows past the panel cap (copy-path entries plus
        // the explorer toggles), so clamp against the tallest it can be.
        ContextMenuTarget::Files { .. } => (220.0, 420.0),
        ContextMenuTarget::FilesHeader => (198.0, 86.0),
        ContextMenuTarget::EditorTabList => {
            let rows = editor_count as f32;
            (250.0, (rows * 28.0 + 16.0).clamp(60.0, 420.0))
        }
        // Room for the close scopes, paths, reveal and the JSON format item.
        ContextMenuTarget::EditorTab(_) => (210.0, 400.0),
        ContextMenuTarget::Tab(_) => (210.0, 210.0),
        ContextMenuTarget::Workspace { .. } => (220.0, 220.0),
        ContextMenuTarget::Group { .. } => (210.0, 124.0),
        ContextMenuTarget::Session { .. } | ContextMenuTarget::SessionArea => (198.0, 62.0),
        ContextMenuTarget::WorkspaceArea => (198.0, 138.0),
        ContextMenuTarget::Host(_) => (210.0, 232.0),
        ContextMenuTarget::AgentStatusLegend => (210.0, 160.0),
        _ => (198.0, 154.0),
    }
}

fn git_file_path(root: &str, path: &str, remote: bool) -> String {
    let relative_path = path.trim_start_matches('/');
    if remote {
        format!("{}/{}", root.trim_end_matches('/'), relative_path)
    } else {
        Path::new(root).join(relative_path).display().to_string()
    }
}

/// "Open in Folder" is a local-only operation; remote paths have no local
/// file-manager location to reveal.
fn file_location_menu_target<'a>(remote: bool, target: Option<&'a str>) -> Option<&'a str> {
    if remote { None } else { target }
}

/// Move the keyboard highlight over the enabled rows. `enabled` holds the
/// visual indices of rows that can run; `current` is the highlight before the
/// move (an index into `enabled`). Wraps from the first/last enabled row.
pub(super) fn next_enabled_index(
    enabled: &[usize],
    current: Option<usize>,
    up: bool,
) -> Option<usize> {
    if enabled.is_empty() {
        return None;
    }
    let next = match (current, up) {
        (Some(position), true) => position.saturating_sub(1),
        (Some(position), false) => (position + 1).min(enabled.len() - 1),
        (None, true) => enabled.len() - 1,
        (None, false) => 0,
    };
    enabled.get(next).copied()
}

impl CobDeckApp {
    pub(super) fn begin_rename(
        &mut self,
        target: RenameTarget,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = match &target {
            RenameTarget::WorkspaceTag { .. } => "tag",
            RenameTarget::GroupName { .. } => "group",
            RenameTarget::Tab(_) | RenameTarget::Pane(_) => "name",
        };
        let input = cx.new(|cx| TextField::new(current, placeholder, false, cx));
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        self.rename = Some(RenameState { target, input });
        cx.notify();
    }

    pub(super) fn open_context_menu(
        &mut self,
        target: ContextMenuTarget,
        x: f32,
        y: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (viewport_width, viewport_height) = logical_window_size(window);
        self.open_context_menu_at_viewport(target, x, y, viewport_width, viewport_height, cx);
    }

    pub(super) fn open_context_menu_at_viewport(
        &mut self,
        target: ContextMenuTarget,
        x: f32,
        y: f32,
        viewport_width: f32,
        viewport_height: f32,
        cx: &mut Context<Self>,
    ) {
        let (menu_width, menu_height) = context_menu_size(&target, self.editors.len());
        let max_x = (viewport_width - menu_width).max(8.0);
        let max_y = (viewport_height - menu_height).max(8.0);
        // The commit split button sits on the right edge of the dock. Anchor its
        // dropdown under the arrow (right-aligned) instead of letting the clamp
        // shove it far to the left.
        let x = if matches!(
            &target,
            ContextMenuTarget::GitCommit
                | ContextMenuTarget::GitActions
                | ContextMenuTarget::AgentStatusLegend
        ) {
            (x - menu_width).max(8.0)
        } else {
            x
        };
        self.context_menu_scroll.set_offset(Point {
            x: px(0.0),
            y: px(0.0),
        });
        self.context_menu = Some(ContextMenuState {
            x: x.clamp(8.0, max_x),
            y: y.clamp(8.0, max_y),
            target,
            selected: None,
        });
        cx.notify();
    }

    pub(super) fn context_item(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        danger: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.context_item_enabled(id, label, danger, true, action, cx)
    }

    pub(super) fn context_item_enabled(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        danger: bool,
        enabled: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = id.into();
        let label = label.into();
        let color = if !enabled {
            self.theme.disabled
        } else if danger {
            self.theme.danger
        } else {
            self.theme.text
        };
        let index = self.context_menu_actions.borrow().len();
        let selected = self.context_menu.as_ref().and_then(|menu| menu.selected) == Some(index);
        let action = Rc::new(action);
        self.context_menu_actions
            .borrow_mut()
            .push(ContextMenuAction {
                enabled,
                run: action.clone(),
            });
        kit::row(
            div().id(id).text_color(rgba(color)),
            &self.theme,
            kit::RowProps {
                height: 28.0,
                padding_left: 12.0,
                clickable: enabled,
                ..kit::RowProps::list().selected(selected && enabled)
            },
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, window, cx| {
                cx.stop_propagation();
                if !enabled {
                    return;
                }
                this.context_menu = None;
                action(this, window, cx);
                cx.notify();
            }),
        )
        .child(label)
        .into_any_element()
    }

    pub(super) fn render_context_menu(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Rebuilt with every paint; the keyboard handler uses the last list,
        // which matches exactly what was on screen when the key was pressed.
        self.context_menu_actions.borrow_mut().clear();
        let Some(menu) = self.context_menu.as_ref() else {
            return div().into_any_element();
        };
        let mut items = Vec::new();
        match &menu.target {
            ContextMenuTarget::Workspace { host, id } => {
                let workspace = match host {
                    Some(host) if self.active_host_id().as_deref() != Some(host.as_str()) => self
                        .hosts
                        .get(host)
                        .and_then(|slot| slot.state.workspaces.get(id)),
                    _ => self.workspaces.get(id),
                };
                let Some(workspace) = workspace else {
                    return div().into_any_element();
                };
                let show_terminals = workspace.show_terminals;
                let tag = workspace.tag().map(str::to_string);
                let host_for_toggle = host.clone();
                let id_for_toggle = id.clone();
                let label = if show_terminals {
                    format!("✓ {}", self.tr("Show terminals", "显示终端"))
                } else {
                    self.tr("Show terminals", "显示终端").to_string()
                };
                items.push(self.context_item(
                    "ctx-workspace-terminals",
                    label,
                    false,
                    move |this, _window, cx| {
                        this.toggle_workspace_terminals_on(
                            host_for_toggle.as_deref(),
                            &id_for_toggle,
                            cx,
                        );
                    },
                    cx,
                ));
                let host_for_tag = host.clone();
                let id_for_tag = id.clone();
                let current_tag = tag.clone().unwrap_or_default();
                items.push(self.context_item(
                    "ctx-workspace-tag",
                    if tag.is_some() {
                        self.tr("Change tag…", "修改标签…")
                    } else {
                        self.tr("Set tag…", "设置标签…")
                    },
                    false,
                    move |this, window, cx| {
                        this.begin_rename(
                            RenameTarget::WorkspaceTag {
                                host: host_for_tag.clone(),
                                id: id_for_tag.clone(),
                            },
                            &current_tag,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                if tag.is_some() {
                    let host_for_clear = host.clone();
                    let id_for_clear = id.clone();
                    items.push(self.context_item(
                        "ctx-workspace-clear-tag",
                        self.tr("Clear tag", "清除标签"),
                        false,
                        move |this, _window, cx| {
                            this.set_workspace_tag(
                                host_for_clear.as_deref(),
                                &id_for_clear,
                                None,
                                cx,
                            );
                        },
                        cx,
                    ));
                }
                items.push(
                    div()
                        .mx_2()
                        .my_1()
                        .h(px(1.0))
                        .bg(rgba(self.theme.separator))
                        .into_any_element(),
                );
                let host_for_close = host.clone();
                let id_for_close = id.clone();
                items.push(self.context_item(
                    "ctx-workspace-close",
                    self.tr("Close workspace…", "关闭工作区…"),
                    true,
                    move |this, _window, cx| {
                        this.request_remove_workspace(host_for_close.clone(), &id_for_close, cx);
                    },
                    cx,
                ));
            }
            ContextMenuTarget::Session {
                workspace_id,
                tab_id,
                pane_id,
            } => {
                // Only the active workspace has a row menu. A session from
                // another workspace is reached by its left click, which
                // switches there; right-clicking such a row opens nothing.
                if self.workspaces.active_id() != Some(workspace_id.as_str()) {
                    return div().into_any_element();
                }
                let exists = self
                    .layout
                    .tab(tab_id)
                    .is_some_and(|tab| tab.leaves().contains(&pane_id.as_str()));
                if !exists {
                    return div().into_any_element();
                }
                let pane_for_close = pane_id.clone();
                items.push(self.context_item(
                    "ctx-session-close",
                    self.tr("Close session", "关闭会话"),
                    true,
                    move |this, _window, cx| {
                        this.close_pane(&pane_for_close, cx);
                    },
                    cx,
                ));
            }
            ContextMenuTarget::SessionArea => {
                let all = self.sessions_show_all;
                items.push(self.context_item(
                    "ctx-sessions-scope",
                    if all {
                        self.tr("Show current workspace only", "仅显示当前工作区")
                    } else {
                        self.tr("Show all sessions", "显示全部会话")
                    },
                    false,
                    move |this, _window, cx| {
                        this.sessions_show_all = !all;
                        cx.notify();
                    },
                    cx,
                ));
            }
            ContextMenuTarget::Group { host, id } => {
                let group = match host {
                    Some(host) if self.active_host_id().as_deref() != Some(host.as_str()) => self
                        .hosts
                        .get(host)
                        .and_then(|slot| slot.state.workspaces.group(id)),
                    _ => self.workspaces.group(id),
                };
                let Some(group) = group else {
                    return div().into_any_element();
                };
                let name = group.name.clone();
                let host_for_new = host.clone();
                let id_for_new = id.clone();
                items.push(self.context_item(
                    "ctx-group-new-workspace",
                    self.tr("New workspace…", "新建工作区…"),
                    false,
                    move |this, window, cx| {
                        this.request_new_workspace_in_group(
                            host_for_new.as_deref(),
                            &id_for_new,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                let host_for_rename = host.clone();
                let id_for_rename = id.clone();
                items.push(self.context_item(
                    "ctx-group-rename",
                    self.tr("Rename group", "重命名分组"),
                    false,
                    move |this, window, cx| {
                        this.begin_rename(
                            RenameTarget::GroupName {
                                host: host_for_rename.clone(),
                                id: id_for_rename.clone(),
                            },
                            &name,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                let host_for_dissolve = host.clone();
                let id_for_dissolve = id.clone();
                items.push(self.context_item(
                    "ctx-group-dissolve",
                    self.tr("Dissolve group", "解散分组"),
                    false,
                    move |this, _window, cx| {
                        this.dissolve_group_on_host(
                            host_for_dissolve.as_deref(),
                            &id_for_dissolve,
                            cx,
                        );
                    },
                    cx,
                ));
            }
            ContextMenuTarget::WorkspaceArea => {
                let active_host = self.active_host_id();
                items.push(self.context_item(
                    "ctx-workspace-new",
                    self.tr("New workspace…", "新建工作区…"),
                    false,
                    move |this, window, cx| match &active_host {
                        Some(host) => this.request_new_workspace_on_host(host, window, cx),
                        None => this.open_workspace_modal(window, cx),
                    },
                    cx,
                ));
                let group_host = self.active_host_id();
                items.push(self.context_item(
                    "ctx-workspace-new-group",
                    self.tr("New group", "新建分组"),
                    false,
                    move |this, window, cx| {
                        this.create_group_on_host(group_host.as_deref(), window, cx);
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-workspace-new-window",
                    self.tr("New Window", "新建窗口"),
                    false,
                    |this, _window, cx| {
                        if let Err(error) = this.open_local_window(cx) {
                            this.error = Some(error);
                        }
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-workspace-ssh",
                    self.tr("SSH connection…", "SSH 连接…"),
                    false,
                    |this, _window, cx| {
                        this.open_ssh_picker(cx);
                    },
                    cx,
                ));
            }
            ContextMenuTarget::Host(host_id) => {
                if self.identity_for(host_id).is_none() {
                    return div().into_any_element();
                }
                let connected = self.host_is_connected(host_id);
                let host_for_new = host_id.clone();
                items.push(self.context_item(
                    "ctx-host-new",
                    self.tr("New workspace…", "新建工作区…"),
                    false,
                    move |this, window, cx| {
                        this.request_new_workspace_on_host(&host_for_new, window, cx);
                    },
                    cx,
                ));
                let host_for_group = host_id.clone();
                items.push(self.context_item(
                    "ctx-host-new-group",
                    self.tr("New group", "新建分组"),
                    false,
                    move |this, window, cx| {
                        this.create_group_on_host(Some(&host_for_group), window, cx);
                    },
                    cx,
                ));
                let host_for_disconnect = host_id.clone();
                items.push(self.context_item_enabled(
                    "ctx-host-disconnect",
                    self.tr("Disconnect", "断开连接"),
                    true,
                    connected,
                    move |this, _window, cx| {
                        this.request_host_action(
                            PendingHostAction::Disconnect(host_for_disconnect.clone()),
                            cx,
                        );
                    },
                    cx,
                ));
                let host_for_close = host_id.clone();
                items.push(self.context_item_enabled(
                    "ctx-host-close-all",
                    self.tr("Close all workspaces…", "关闭全部…"),
                    true,
                    connected,
                    move |this, _window, cx| {
                        this.request_host_action(
                            PendingHostAction::CloseAll(host_for_close.clone()),
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(
                    div()
                        .mx_2()
                        .my_1()
                        .h(px(1.0))
                        .bg(rgba(self.theme.separator))
                        .into_any_element(),
                );
                let host_for_popout = host_id.clone();
                items.push(self.context_item_enabled(
                    "ctx-host-pop-out",
                    self.tr("Move to new window…", "移到新窗口…"),
                    true,
                    connected,
                    move |this, _window, cx| {
                        this.request_host_action(
                            PendingHostAction::PopOut(host_for_popout.clone()),
                            cx,
                        );
                    },
                    cx,
                ));
            }
            ContextMenuTarget::AgentStatusLegend => {
                items.push(
                    div()
                        .px_3()
                        .pt_1()
                        .pb_2()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgba(self.theme.muted))
                        .child(self.tr("STATUS COLOURS", "指示灯颜色"))
                        .into_any_element(),
                );
                for (tone, label) in [
                    (
                        theme::Tone::Warn,
                        self.tr("Working (blinking)", "工作中（闪烁）"),
                    ),
                    (theme::Tone::Warn, self.tr("Thinking", "思考中")),
                    (
                        theme::Tone::Danger,
                        self.tr("Waiting / Blocked / Error", "等待输入 / 被阻塞 / 错误"),
                    ),
                    (
                        theme::Tone::Success,
                        self.tr("Finished, unviewed", "已完成，未查看"),
                    ),
                    (
                        theme::Tone::Muted,
                        self.tr("Idle (viewed)", "空闲（已查看）"),
                    ),
                    (
                        theme::Tone::Muted,
                        self.tr("Starting / Exited", "启动中 / 已退出"),
                    ),
                ] {
                    items.push(
                        div()
                            .px_3()
                            .py_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .text_color(rgba(self.theme.text_secondary))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(rgba(self.theme.tone(tone))),
                            )
                            .child(label)
                            .into_any_element(),
                    );
                }
            }
            ContextMenuTarget::Tab(tab_id) => {
                let Some(index) = self.layout.tabs.iter().position(|tab| &tab.id == tab_id) else {
                    return div().into_any_element();
                };
                let count = self.layout.tabs.len();
                let tab_id_for_rename = tab_id.clone();
                let title = self
                    .layout
                    .tab(tab_id)
                    .map(|tab| tab.title.clone())
                    .unwrap_or_default();
                items.push(self.context_item(
                    "ctx-rename-tab",
                    self.tr("Rename tab", "重命名标签"),
                    false,
                    move |this, window, cx| {
                        this.begin_rename(
                            RenameTarget::Tab(tab_id_for_rename.clone()),
                            &title,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                for (id, label, scope, enabled) in [
                    (
                        "ctx-close-tab",
                        self.tr("Close tab", "关闭标签"),
                        TabCloseScope::This,
                        true,
                    ),
                    (
                        "ctx-close-other-tabs",
                        self.tr("Close others", "关闭其他"),
                        TabCloseScope::Others,
                        count > 1,
                    ),
                    (
                        "ctx-close-tabs-right",
                        self.tr("Close to the right", "关闭右侧"),
                        TabCloseScope::Right,
                        index + 1 < count,
                    ),
                    (
                        "ctx-close-tabs-left",
                        self.tr("Close to the left", "关闭左侧"),
                        TabCloseScope::Left,
                        index > 0,
                    ),
                    (
                        "ctx-close-all-tabs",
                        self.tr("Close all", "全部关闭"),
                        TabCloseScope::All,
                        true,
                    ),
                ] {
                    let tab_id = tab_id.clone();
                    items.push(self.context_item_enabled(
                        id,
                        label,
                        true,
                        enabled,
                        move |this, _window, cx| {
                            this.close_tab_scope(&tab_id, scope, cx);
                        },
                        cx,
                    ));
                }
            }
            ContextMenuTarget::EditorTab(path) => {
                let Some(index) = self.editors.iter().position(|file| &file.path == path) else {
                    return div().into_any_element();
                };
                let count = self.editors.len();
                let saved_available = self.editors.iter().any(|file| !file.dirty());
                let preview = self.editors.get(index).is_some_and(|file| file.tab_preview);
                let has_path = self.editor_tab_paths(path).is_some();
                let separator = || {
                    div()
                        .mx_2()
                        .my_1()
                        .h(px(1.0))
                        .bg(rgba(self.theme.separator))
                        .into_any_element()
                };
                for (id, label, scope, enabled) in [
                    (
                        "ctx-editor-close",
                        self.tr("Close", "关闭标签"),
                        EditorCloseScope::This,
                        true,
                    ),
                    (
                        "ctx-editor-close-others",
                        self.tr("Close others", "关闭其他"),
                        EditorCloseScope::Others,
                        count > 1,
                    ),
                    (
                        "ctx-editor-close-right",
                        self.tr("Close to the right", "关闭右侧"),
                        EditorCloseScope::Right,
                        index + 1 < count,
                    ),
                    (
                        "ctx-editor-close-left",
                        self.tr("Close to the left", "关闭左侧"),
                        EditorCloseScope::Left,
                        index > 0,
                    ),
                    (
                        "ctx-editor-close-saved",
                        self.tr("Close saved", "关闭已保存"),
                        EditorCloseScope::Saved,
                        saved_available,
                    ),
                    (
                        "ctx-editor-close-all",
                        self.tr("Close all", "全部关闭"),
                        EditorCloseScope::All,
                        true,
                    ),
                ] {
                    let tab_path = path.clone();
                    items.push(self.context_item_enabled(
                        id,
                        label,
                        false,
                        enabled,
                        move |this, _window, cx| {
                            this.close_editor_scope(&tab_path, scope, cx);
                        },
                        cx,
                    ));
                }
                items.push(separator());
                let copy_path = path.clone();
                items.push(self.context_item_enabled(
                    "ctx-editor-copy-path",
                    self.tr("Copy path", "复制路径"),
                    false,
                    has_path,
                    move |this, _window, cx| {
                        this.copy_editor_tab_path(&copy_path, false, cx);
                    },
                    cx,
                ));
                let copy_relative = path.clone();
                items.push(self.context_item_enabled(
                    "ctx-editor-copy-relative-path",
                    self.tr("Copy relative path", "复制相对路径"),
                    false,
                    has_path,
                    move |this, _window, cx| {
                        this.copy_editor_tab_path(&copy_relative, true, cx);
                    },
                    cx,
                ));
                items.push(separator());
                let reveal_path = path.clone();
                items.push(self.context_item_enabled(
                    "ctx-editor-reveal",
                    self.tr("Reveal in Explorer", "在文件树中显示"),
                    false,
                    has_path,
                    move |this, _window, cx| {
                        this.reveal_editor_tab_in_explorer(&reveal_path, cx);
                    },
                    cx,
                ));
                if preview {
                    let keep_path = path.clone();
                    items.push(self.context_item(
                        "ctx-editor-keep-open",
                        self.tr("Keep open", "固定标签"),
                        false,
                        move |this, _window, cx| {
                            this.keep_editor_tab_open(&keep_path, cx);
                        },
                        cx,
                    ));
                }
                let can_format = self.editors.get(index).is_some_and(|file| {
                    file.language == "json"
                        && !file.binary
                        && !file.read_only
                        && file.diff.is_none()
                });
                if can_format {
                    let format_path = path.clone();
                    items.push(separator());
                    items.push(self.context_item(
                        "ctx-editor-format-json",
                        self.tr("Format JSON", "格式化 JSON"),
                        false,
                        move |this, _window, cx| {
                            if let Some(index) = this
                                .editors
                                .iter()
                                .position(|file| file.path == format_path)
                            {
                                this.active_editor = index;
                            }
                            this.format_json_document(cx);
                        },
                        cx,
                    ));
                }
            }
            ContextMenuTarget::EditorTabList => {
                let active = self.active_editor;
                let entries: Vec<(usize, String, bool, bool)> = self
                    .editors
                    .iter()
                    .enumerate()
                    .map(|(index, file)| {
                        (index, editor_tab_label(file), file.dirty(), index == active)
                    })
                    .collect();
                for (index, label, dirty, is_active) in entries {
                    let marker = if is_active { "✓" } else { " " };
                    let dot = if dirty { "● " } else { "" };
                    items.push(self.context_item(
                        SharedString::from(format!("ctx-open-editor-{index}")),
                        format!("{marker} {dot}{label}"),
                        false,
                        move |this, _window, cx| this.activate_editor(index, cx),
                        cx,
                    ));
                }
            }
            ContextMenuTarget::Pane { tab_id, pane_id } => {
                let tab_id_for_split = tab_id.clone();
                let pane_for_split = pane_id.clone();
                let pane_for_close = pane_id.clone();
                let pane_for_rename = pane_id.clone();
                // Match the header: SSH panes display the shell name (`bash`)
                // rather than the generated `user@host` title.
                let title = self
                    .panes
                    .get(pane_id)
                    .map(|pane| self.pane_header_label(pane))
                    .unwrap_or_default();
                items.push(self.context_item(
                    "ctx-rename-pane",
                    self.tr("Rename pane", "重命名窗格"),
                    false,
                    move |this, window, cx| {
                        this.begin_rename(
                            RenameTarget::Pane(pane_for_rename.clone()),
                            &title,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-split-right",
                    self.tr("Split right", "向右分屏"),
                    false,
                    move |this, window, cx| {
                        this.split_pane(
                            tab_id_for_split.clone(),
                            pane_for_split.clone(),
                            SplitDirection::Row,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                let tab_id_for_down = tab_id.clone();
                let pane_for_down = pane_id.clone();
                items.push(self.context_item(
                    "ctx-split-down",
                    self.tr("Split down", "向下分屏"),
                    false,
                    move |this, window, cx| {
                        this.split_pane(
                            tab_id_for_down.clone(),
                            pane_for_down.clone(),
                            SplitDirection::Column,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-close-pane",
                    self.tr("Close pane", "关闭窗格"),
                    true,
                    move |this, _window, cx| {
                        this.close_pane(&pane_for_close, cx);
                    },
                    cx,
                ));
            }
            ContextMenuTarget::FilesHeader => {
                items.push(self.context_item(
                    "ctx-files-copy-root-path",
                    self.tr("Copy workspace path", "复制工作区路径"),
                    false,
                    |this, _window, cx| this.copy_workspace_path(cx),
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-files-refresh",
                    self.tr("Refresh", "刷新"),
                    false,
                    move |this, _window, cx| this.refresh_files_tree(None, cx),
                    cx,
                ));
            }
            ContextMenuTarget::Files { remote, target } => {
                let remote = *remote;
                let paste_target = target.clone();
                let new_file_target = target.clone();
                let new_dir_target = target.clone();
                let refresh_target = target.clone();
                let has_selection = if remote {
                    self.tree.selected_path().is_some()
                } else {
                    self.tree.selected_path().is_some()
                };
                let separator = || {
                    div()
                        .mx_2()
                        .my_1()
                        .h(px(1.0))
                        .bg(rgba(self.theme.separator))
                        .into_any_element()
                };
                items.push(self.context_item(
                    "ctx-files-new-file",
                    self.tr("New file", "新建文件"),
                    false,
                    move |this, window, cx| {
                        this.start_inline_file_new(
                            remote,
                            false,
                            new_file_target.clone(),
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-files-new-dir",
                    self.tr("New folder", "新建目录"),
                    false,
                    move |this, window, cx| {
                        this.start_inline_file_new(
                            remote,
                            true,
                            new_dir_target.clone(),
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                // The menu is rebuilt on every frame while it is open; share
                // the selection between the copy and cut actions instead of
                // cloning it for each.
                let selected_paths = Rc::new(if remote {
                    self.tree.explorer.selected_paths()
                } else {
                    self.tree.explorer.selected_paths()
                });
                let compare_paths = Rc::new(self.tree.explorer.selected_paths_in_selection_order());
                let can_compare = compare_paths.len() == 2
                    && compare_paths.iter().all(|path| {
                        self.tree
                            .explorer
                            .find(path)
                            .is_some_and(|node| !node.is_dir())
                    });
                let can_copy = !selected_paths.is_empty();
                // Delete acts on the whole selection, not just the row under
                // the pointer. A selected folder already covers the selected
                // rows beneath it, so those are dropped before the dialog.
                let delete_targets = Rc::new(top_level_delete_targets(&selected_paths));
                let can_delete = !delete_targets.is_empty();
                let can_paste = self
                    .file_clipboard
                    .as_ref()
                    .is_some_and(|clipboard| clipboard.remote == remote);

                items.push(separator());
                let copy_paths = selected_paths.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-copy",
                    self.tr("Copy", "复制"),
                    false,
                    can_copy,
                    move |this, _window, cx| {
                        this.write_local_files_to_system_clipboard(&copy_paths, remote, false);
                        this.file_clipboard = Some(FileClipboard {
                            paths: (*copy_paths).clone(),
                            cut: false,
                            remote,
                        });
                        cx.notify();
                    },
                    cx,
                ));
                let cut_paths = selected_paths.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-cut",
                    self.tr("Cut", "剪切"),
                    false,
                    can_copy,
                    move |this, _window, cx| {
                        this.write_local_files_to_system_clipboard(&cut_paths, remote, true);
                        this.file_clipboard = Some(FileClipboard {
                            paths: (*cut_paths).clone(),
                            cut: true,
                            remote,
                        });
                        cx.notify();
                    },
                    cx,
                ));
                let paste_destination = paste_target.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-paste",
                    self.tr("Paste", "粘贴"),
                    false,
                    can_paste,
                    move |this, _window, cx| {
                        this.paste_files(paste_destination.clone(), cx);
                    },
                    cx,
                ));
                let compare_paths_for_action = compare_paths.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-compare",
                    self.tr("Compare Selected", "对比选中"),
                    false,
                    can_compare,
                    move |this, _window, cx| {
                        let [left, right] = compare_paths_for_action.as_slice() else {
                            return;
                        };
                        this.open_file_comparison(left, right, cx);
                    },
                    cx,
                ));
                items.push(separator());
                items.push(self.context_item_enabled(
                    "ctx-files-rename",
                    self.tr("Rename", "重命名"),
                    false,
                    has_selection,
                    move |this, window, cx| {
                        this.start_inline_file_rename(remote, window, cx);
                    },
                    cx,
                ));
                let delete_paths = delete_targets.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-delete",
                    self.tr("Delete", "删除"),
                    true,
                    can_delete,
                    move |this, _window, cx| {
                        this.open_file_delete_dialog((*delete_paths).clone(), cx);
                    },
                    cx,
                ));
                items.push(separator());
                items.push(self.context_item_enabled(
                    "ctx-files-insert-path",
                    self.tr("Insert path in terminal", "插入路径到终端"),
                    false,
                    has_selection,
                    move |this, _window, cx| {
                        this.insert_selected_path(cx);
                    },
                    cx,
                ));
                items.push(separator());
                if target.is_some() {
                    // The row menu copies the selection; the header/blank menu
                    // copies the workspace root shown above the tree.
                    items.push(self.context_item_enabled(
                        "ctx-files-copy-path",
                        self.tr("Copy path", "复制路径"),
                        false,
                        has_selection,
                        move |this, _window, cx| {
                            this.copy_selected_paths(false, cx);
                        },
                        cx,
                    ));
                    items.push(self.context_item_enabled(
                        "ctx-files-copy-relative-path",
                        self.tr("Copy relative path", "复制相对路径"),
                        false,
                        has_selection,
                        move |this, _window, cx| {
                            this.copy_selected_paths(true, cx);
                        },
                        cx,
                    ));
                    if let Some(path) = file_location_menu_target(remote, target.as_deref()) {
                        let path = path.to_string();
                        items.push(self.context_item(
                            "ctx-files-open-location",
                            self.tr("Open in Folder", "打开文件位置"),
                            false,
                            move |this, _window, cx| this.open_in_folder(&path, cx),
                            cx,
                        ));
                    }
                } else {
                    items.push(self.context_item(
                        "ctx-files-copy-root-path",
                        self.tr("Copy workspace path", "复制工作区路径"),
                        false,
                        |this, _window, cx| this.copy_workspace_path(cx),
                        cx,
                    ));
                }
                items.push(separator());
                items.push(self.context_item(
                    "ctx-files-refresh",
                    self.tr("Refresh", "刷新"),
                    false,
                    move |this, _window, cx| {
                        this.refresh_files_tree(refresh_target.as_deref(), cx);
                    },
                    cx,
                ));
                let sort_label = match self.settings.explorer.sort_order {
                    ExplorerSortOrder::Default => self.tr("Sort: name", "排序：名称"),
                    ExplorerSortOrder::Mixed => self.tr("Sort: mixed", "排序：混合"),
                    ExplorerSortOrder::FilesFirst => {
                        self.tr("Sort: folders first", "排序：目录优先")
                    }
                    ExplorerSortOrder::Type => self.tr("Sort: type", "排序：类型"),
                    ExplorerSortOrder::Modified => self.tr("Sort: modified", "排序：修改时间"),
                };
                items.push(self.context_item(
                    "ctx-files-sort",
                    sort_label,
                    false,
                    move |this, _window, cx| this.cycle_explorer_sort(cx),
                    cx,
                ));
                let show_hidden = self.settings.explorer.show_hidden;
                items.push(self.context_item(
                    "ctx-files-hidden",
                    format!(
                        "{}{}",
                        if show_hidden { "✓ " } else { "   " },
                        self.tr("Show hidden files", "显示隐藏文件")
                    ),
                    false,
                    move |this, _window, cx| {
                        this.toggle_show_hidden(cx);
                    },
                    cx,
                ));
            }
            ContextMenuTarget::GitCommit => {
                items.push(self.context_item(
                    "ctx-git-commit",
                    self.tr("Commit", "提交"),
                    false,
                    |this, _window, cx| this.git_commit(cx),
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-git-commit-push",
                    self.tr("Commit & Push", "提交并推送"),
                    false,
                    |this, _window, cx| this.git_commit_and_push(cx),
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-git-sync",
                    self.tr("Sync branch", "同步分支"),
                    false,
                    |this, _window, cx| this.git_sync(cx),
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-git-publish",
                    self.tr("Publish branch", "发布分支"),
                    false,
                    |this, _window, cx| this.git_publish(cx),
                    cx,
                ));
                if self
                    .scm
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.operation.is_active())
                {
                    items.push(self.context_item(
                        "ctx-git-continue",
                        self.tr("Continue operation", "继续操作"),
                        false,
                        |this, _window, cx| this.git_continue(cx),
                        cx,
                    ));
                }
            }
            ContextMenuTarget::GitActions => {
                items.push(self.context_item(
                    "ctx-git-fetch",
                    self.tr("Fetch", "抓取"),
                    false,
                    |this, _window, cx| this.git_remote(GitRemote::Fetch, cx),
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-git-pull",
                    self.tr("Pull", "拉取"),
                    false,
                    |this, _window, cx| this.git_remote(GitRemote::Pull, cx),
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-git-push",
                    self.tr("Push", "推送"),
                    false,
                    |this, _window, cx| this.git_remote(GitRemote::Push, cx),
                    cx,
                ));
                let stash_available = self.remote_git.is_none();
                items.push(self.context_item_enabled(
                    "ctx-git-stash",
                    if stash_available {
                        self.tr("Stash changes", "储藏更改").to_string()
                    } else {
                        self.tr(
                            "Stash changes (not available over SSH)",
                            "储藏更改（SSH 窗口暂不支持）",
                        )
                        .to_string()
                    },
                    false,
                    stash_available,
                    |this, _window, cx| this.stash_changes(cx),
                    cx,
                ));
            }
            ContextMenuTarget::GitResource { section, path } => {
                let kind = *section;
                let target_path = path.clone();
                let file = self.git_status.as_ref().and_then(|status| {
                    status
                        .files
                        .iter()
                        .find(|file| file.path.as_str() == path.as_str())
                });
                let orig = file.and_then(|file| file.orig_path.clone());
                let selected = self.scm.paths_in(kind);
                let paths = Rc::new(if selected.iter().any(|selected| selected == path) {
                    selected
                } else {
                    vec![target_path.clone()]
                });
                let count = paths.len();

                let open_change_path = target_path.clone();
                items.push(self.context_item(
                    "ctx-git-open-change",
                    self.tr("Open changes", "打开更改"),
                    false,
                    move |this, _window, cx| {
                        this.open_diff(
                            &open_change_path,
                            orig.as_deref(),
                            kind == ScmSectionKind::Staged,
                            cx,
                        );
                    },
                    cx,
                ));
                let open_file_path = target_path.clone();
                items.push(self.context_item(
                    "ctx-git-open-file",
                    self.tr("Open file", "打开文件"),
                    false,
                    move |this, window, cx| {
                        this.open_git_file(&open_file_path, window, cx);
                    },
                    cx,
                ));
                let copy_root = self
                    .remote_git
                    .as_ref()
                    .map(|remote| (remote.root.clone(), true))
                    .or_else(|| {
                        self.git_status
                            .as_ref()
                            .map(|status| (status.root.to_string_lossy().into_owned(), false))
                    });
                let copy_path = target_path.clone();
                items.push(self.context_item_enabled(
                    "ctx-git-copy-file-path",
                    self.tr("Copy file path", "复制文件路径"),
                    false,
                    copy_root.is_some(),
                    move |_this, _window, cx| {
                        if let Some((root, remote)) = copy_root.as_ref() {
                            let text = git_file_path(root, &copy_path, *remote);
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    },
                    cx,
                ));
                if kind == ScmSectionKind::Staged {
                    let paths = paths.clone();
                    items.push(self.context_item(
                        "ctx-git-unstage-selected",
                        format!("{} ({})", self.tr("Unstage", "取消暂存"), count),
                        false,
                        move |this, _window, cx| this.git_unstage_many((*paths).clone(), cx),
                        cx,
                    ));
                } else {
                    let paths = paths.clone();
                    let label = if kind == ScmSectionKind::Merge {
                        self.tr("Resolve", "标记为已解决")
                    } else {
                        self.tr("Stage", "暂存")
                    };
                    items.push(self.context_item(
                        "ctx-git-stage-selected",
                        format!("{} ({})", label, count),
                        false,
                        move |this, _window, cx| this.git_stage_many((*paths).clone(), cx),
                        cx,
                    ));
                }
                if kind != ScmSectionKind::Merge {
                    let path = target_path.clone();
                    items.push(self.context_item_enabled(
                        "ctx-git-discard-selected",
                        if kind == ScmSectionKind::Staged {
                            self.tr("Discard staged changes", "丢弃暂存更改")
                        } else {
                            self.tr("Discard changes", "丢弃更改")
                        },
                        true,
                        count == 1,
                        move |this, _window, cx| {
                            this.pending_discard = Some(PendingDiscard {
                                paths: vec![path.clone()],
                                label: path.clone(),
                                staged: kind == ScmSectionKind::Staged,
                            });
                            cx.notify();
                        },
                        cx,
                    ));
                }
                items.push(self.context_item(
                    "ctx-git-refresh-resource",
                    self.tr("Refresh", "刷新"),
                    false,
                    |this, _window, cx| this.refresh_git(cx),
                    cx,
                ));
            }
        }

        // Same sizing authority as the clamp in `open_context_menu`; two
        // different widths made the panel drift away from its anchor.
        let (menu_width, _) = context_menu_size(&menu.target, self.editors.len());
        let panel = div()
            .id("context-menu-panel")
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(menu_width))
            .max_h(px(420.0))
            .py_1()
            .rounded(px(self.theme.metrics().radius_md))
            .bg(rgba(self.theme.panel_alt))
            .border_1()
            .border_color(rgba(self.theme.border_strong))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.context_menu_scroll)
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _window, cx| {
                let delta = event.delta.pixel_delta(px(20.0));
                let handle = &this.context_menu_scroll;
                let offset = handle.offset();
                let max_y = f32::from(handle.max_offset().y);
                let next = (f32::from(offset.y) + f32::from(delta.y)).clamp(-max_y, 0.0);
                handle.set_offset(Point {
                    x: px(0.0),
                    y: px(next),
                });
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(items);
        // Fade only: the panel is absolutely positioned at the click point, so
        // a relative offset animation would move it away from its anchor.
        let panel = crate::ui::motion::fade_in(panel, "context-menu-enter", self.enter_animation());

        kit::hit_layer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .child(panel)
            .into_any_element()
    }

    pub(super) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.rename.take() else {
            return;
        };
        let value = state.input.read(cx).value().trim().to_string();
        if value.is_empty() {
            return;
        }
        match &state.target {
            RenameTarget::Tab(tab_id) => {
                self.layout.rename_tab(tab_id, value);
                self.persist_layouts(cx);
            }
            RenameTarget::Pane(pane_id) => {
                if let Some(pane) = self.panes.get_mut(pane_id) {
                    pane.title = value;
                }
                self.persist_layouts(cx);
            }
            RenameTarget::WorkspaceTag { host, id } => {
                self.set_workspace_tag(host.as_deref(), id, Some(value), cx);
            }
            RenameTarget::GroupName { host, id } => {
                self.rename_group_on_host(host.as_deref(), id, value, cx);
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{file_location_menu_target, git_file_path, next_enabled_index};

    #[test]
    fn open_in_folder_is_only_available_for_local_rows() {
        assert_eq!(
            file_location_menu_target(false, Some("src/main.rs")),
            Some("src/main.rs")
        );
        assert_eq!(file_location_menu_target(true, Some("src/main.rs")), None);
        assert_eq!(file_location_menu_target(false, None), None);
    }

    #[test]
    fn keyboard_navigation_skips_disabled_rows_and_stops_at_the_edges() {
        let enabled = [0, 2, 5];
        assert_eq!(next_enabled_index(&enabled, None, false), Some(0));
        assert_eq!(next_enabled_index(&enabled, None, true), Some(5));
        assert_eq!(next_enabled_index(&enabled, Some(0), false), Some(2));
        assert_eq!(next_enabled_index(&enabled, Some(2), false), Some(5));
        // The highlight stays on the last/first enabled row.
        assert_eq!(next_enabled_index(&enabled, Some(2), false), Some(5));
        assert_eq!(next_enabled_index(&enabled, Some(0), true), Some(0));
        assert_eq!(next_enabled_index(&[], None, false), None);
    }

    #[test]
    fn git_file_paths_join_the_active_root() {
        assert_eq!(
            git_file_path("/home/me/repo/", "/src/main.rs", true),
            "/home/me/repo/src/main.rs"
        );
        assert_eq!(
            git_file_path("workspace", "src/main.rs", false),
            Path::new("workspace")
                .join("src/main.rs")
                .display()
                .to_string()
        );
    }
}
