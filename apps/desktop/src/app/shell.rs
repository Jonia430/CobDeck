//! Application shell rendering: sidebar, tab bar, panes, status bar and title bar.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

impl CobDeckApp {
    pub(super) fn sidebar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_workspace_id = self.workspaces.active_id().map(str::to_string);
        let workspaces_empty = self.workspaces.workspaces().is_empty();
        let mut workspace_groups = Vec::new();
        for workspace in self.workspaces.workspaces() {
            let is_active = active_workspace_id.as_deref() == Some(workspace.id.as_str());
            let show_terminals = workspace.show_terminals;
            let sessions = if is_active {
                collect_sidebar_sessions(
                    &self.theme,
                    &workspace.id,
                    &self.layout,
                    Some(&self.panes),
                    None,
                    true,
                    show_terminals,
                )
            } else if let Some(space) = self.spaces.get(&workspace.id) {
                collect_sidebar_sessions(
                    &self.theme,
                    &workspace.id,
                    &space.layout,
                    Some(&space.panes),
                    None,
                    false,
                    show_terminals,
                )
            } else if let Some(stored) = self.stored_layouts.spaces.get(&workspace.id) {
                collect_sidebar_sessions(
                    &self.theme,
                    &workspace.id,
                    &stored.layout,
                    None,
                    Some(stored),
                    false,
                    show_terminals,
                )
            } else {
                Vec::new()
            };
            let session_count = sessions.len();
            let expanded = !self.collapsed_workspaces.contains(&workspace.id);
            let workspace_id = workspace.id.clone();
            let menu_id = workspace.id.clone();
            let toggle_id = workspace.id.clone();
            let remove_id = workspace.id.clone();
            let workspace_name = workspace.name.clone();

            let header = div()
                .id(SharedString::from(format!("workspace-{}", workspace.id)))
                .mx_2()
                .px_1()
                .py_1()
                .rounded_md()
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .when(is_active, |this| this.bg(rgba(self.theme.selected)))
                .hover(|style| style.bg(rgba(self.theme.hover)))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.switch_workspace(&workspace_id, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(
                            ContextMenuTarget::Workspace(menu_id.clone()),
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
                    }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "toggle-workspace-{}",
                            toggle_id
                        )))
                        .w(px(16.0))
                        .py_1()
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(rgba(self.theme.muted))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(self.theme.text)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            toggle_workspace_fold(&mut this.collapsed_workspaces, &toggle_id);
                            cx.notify();
                        }))
                        .child(if expanded { "▾" } else { "▸" }),
                )
                .child(div().size(px(5.0)).rounded_full().bg(if is_active {
                    rgba(self.theme.accent)
                } else {
                    rgba(self.theme.disabled)
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .truncate()
                        .text_sm()
                        .text_color(if is_active {
                            rgba(self.theme.text)
                        } else {
                            rgba(self.theme.text_secondary)
                        })
                        .child(workspace_name),
                )
                .child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .text_xs()
                        .text_color(rgba(self.theme.dim))
                        .child(session_count.to_string()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("remove-workspace-{remove_id}")))
                        .px_1()
                        .rounded_sm()
                        .text_xs()
                        .text_color(rgba(self.theme.muted))
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .bg(rgba(self.theme.danger_bg))
                                .text_color(rgba(self.theme.danger))
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.request_remove_workspace(&remove_id, cx);
                        }))
                        .child("×"),
                );

            let mut group = div()
                .id(SharedString::from(format!(
                    "workspace-group-{}",
                    workspace.id
                )))
                .flex()
                .flex_col()
                .child(header);

            if expanded {
                let mut session_column = div()
                    .ml(px(18.0))
                    .mr_2()
                    .pl(px(4.0))
                    .border_l_1()
                    .border_color(rgba(self.theme.border))
                    .flex()
                    .flex_col();

                if sessions.is_empty() {
                    let empty_label = if show_terminals {
                        self.tr("no sessions", "没有会话")
                    } else {
                        self.tr("no agents", "没有 Agent")
                    };
                    session_column = session_column.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .text_color(rgba(self.theme.dim))
                            .child(empty_label),
                    );
                } else {
                    for session in sessions {
                        let session_id = format!("{}:{}", session.workspace_id, session.pane_id);
                        let workspace_id = session.workspace_id.clone();
                        let tab_id = session.tab_id.clone();
                        let pane_id = session.pane_id.clone();
                        let active = session.active;
                        let status = session.status;
                        let agent_badge = session.agent_tag.clone().map(|(name, color)| {
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px_1()
                                .rounded_sm()
                                .text_xs()
                                .text_color(rgba(color))
                                .child(name)
                        });
                        session_column = session_column.child(
                            div()
                                .id(SharedString::from(format!("session-{session_id}")))
                                .mx_1()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .when(active, |this| this.bg(rgba(self.theme.selected)))
                                .hover(|style| style.bg(rgba(self.theme.hover)))
                                .tooltip({
                                    let status_label = self.tr_status(status);
                                    let tooltip_theme = self.theme.clone();
                                    move |_window, cx| {
                                        cx.new(|_| {
                                            TextTooltip::new(
                                                tooltip_theme.clone(),
                                                vec![status_label.clone()],
                                            )
                                        })
                                        .into()
                                    }
                                })
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    if this.workspaces.active_id() != Some(workspace_id.as_str()) {
                                        this.switch_workspace(&workspace_id, window, cx);
                                    }
                                    if this.layout.activate_tab(&tab_id) {
                                        this.activate_pane(&tab_id, &pane_id, window, cx);
                                    }
                                }))
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(rgba(self.theme.tone(status_tone(status)))),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_sm()
                                        .text_color(if active {
                                            rgba(self.theme.text)
                                        } else {
                                            rgba(self.theme.text_secondary)
                                        })
                                        .child(session.title),
                                )
                                .children(agent_badge),
                        );
                    }
                }

                group = group.child(session_column);
            }

            workspace_groups.push(group.into_any_element());
        }

        div()
            .id("sidebar")
            .w(px(self.settings.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgba(self.theme.panel))
            .on_drag_move::<SidebarResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<SidebarResizeDrag>, _window, cx| {
                    let width = f32::from(event.event.position.x - event.bounds.origin.x);
                    this.settings.sidebar_width = width.clamp(200.0, 360.0);
                    cx.notify();
                },
            ))
            .child(
                div()
                    .px_5()
                    .pt_4()
                    .pb_1()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgba(self.theme.faint))
                            .child(self.tr("WORKSPACE", "工作区")),
                    )
                    .child(
                        div()
                            .id("add-workspace")
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .bg(rgba(self.theme.hover))
                                    .text_color(rgba(self.theme.text))
                            })
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.open_workspace_modal(window, cx);
                            }))
                            .child("+"),
                    ),
            )
            .child(
                div()
                    .id("workspace-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(workspace_groups)
                    .when(workspaces_empty, |this| {
                        this.child(
                            div()
                                .px_5()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(self.theme.dim))
                                .child(self.tr("no workspace", "没有工作区")),
                        )
                    }),
            )
            .when(self.error.is_some(), |this| {
                this.child(
                    div()
                        .mx_3()
                        .mb_2()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(self.theme.danger_bg))
                        .text_xs()
                        .text_color(rgba(self.theme.danger_text))
                        .child(self.error.clone().unwrap_or_default()),
                )
            })
    }

    pub(super) fn sidebar_gutter(&self, cx: &mut Context<Self>) -> AnyElement {
        let group = SharedString::from("sidebar-splitter");
        let drag_theme = self.theme.clone();
        div()
            .relative()
            .w(px(SPLITTER_WIDTH))
            .h_full()
            .flex_shrink_0()
            .child(
                div()
                    .id("sidebar-resizer")
                    // Extends over the sidebar content; keep its clicks from
                    // selecting rows underneath.
                    .occlude()
                    .group(group.clone())
                    .absolute()
                    .top_0()
                    .left(px(-(SPLITTER_GRAB_WIDTH - SPLITTER_WIDTH)))
                    .w(px(SPLITTER_GRAB_WIDTH))
                    .h_full()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_drag(SidebarResizeDrag, move |_, _, _, cx| {
                        cx.new(|_| DragGhost {
                            theme: drag_theme.clone(),
                        })
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .w(px(SPLITTER_WIDTH))
                            .h_full()
                            .bg(rgba(self.theme.border_strong))
                            .group_hover(group, |style| style.bg(rgba(self.theme.accent_border))),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn tab_bar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = Vec::new();
        let active = self.layout.active_tab.clone();
        for tab in &self.layout.tabs {
            let is_active = active.as_deref() == Some(tab.id.as_str());
            let title = tab.title.clone();
            let title_for_label = title.clone();
            let title_for_rename = title.clone();
            // A zoomed pane keeps its split layout alive behind the zoom, so
            // the tab advertises the state next to its name.
            let tab_zoomed = tab.is_zoomed();
            let tab_id = tab.id.clone();
            let tab_id_for_close = tab.id.clone();
            let tab_id_for_rename = tab.id.clone();
            let tab_id_for_menu = tab.id.clone();
            let exited = !tab.leaves().is_empty()
                && tab
                    .leaves()
                    .iter()
                    .filter_map(|pane_id| self.panes.get(*pane_id))
                    .all(|pane| pane.view.read(cx).exit.is_some());
            tabs.push(
                div()
                    .id(SharedString::from(format!("tab-{tab_id}")))
                    .h_full()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_r_1()
                    .border_color(rgba(self.theme.border))
                    .cursor_pointer()
                    .when(is_active, |this| this.bg(rgba(self.theme.panel_alt)))
                    .hover(|style| style.bg(rgba(self.theme.hover)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::Tab(tab_id_for_menu.clone()),
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_click(cx.listener(move |this, event, window, cx| {
                        let is_double = matches!(
                            event,
                            ClickEvent::Mouse(MouseClickEvent { down, .. })
                                if down.click_count >= 2
                        );
                        if is_double {
                            this.begin_rename(
                                RenameTarget::Tab(tab_id_for_rename.clone()),
                                &title_for_rename,
                                window,
                                cx,
                            );
                        } else {
                            this.activate_tab(&tab_id, window, cx);
                        }
                    }))
                    .child(div().size(px(6.0)).rounded_full().bg(if exited {
                        rgba(self.theme.danger)
                    } else {
                        rgba(self.theme.accent)
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if is_active {
                                rgba(self.theme.text)
                            } else {
                                rgba(self.theme.muted)
                            })
                            .child(title_for_label),
                    )
                    .when(tab_zoomed, |this| {
                        this.child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgba(self.theme.accent))
                                .child("Z"),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("close-tab-{tab_id_for_close}")))
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .hover(|style| {
                                style
                                    .text_color(rgba(self.theme.text))
                                    .bg(rgba(self.theme.hover_strong))
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.close_tab(&tab_id_for_close, cx);
                            }))
                            .child("×"),
                    ),
            );
        }

        div()
            .h(px(38.0))
            .flex()
            .items_center()
            .bg(rgba(self.theme.panel))
            .border_b_1()
            .border_color(rgba(self.theme.border))
            .children(tabs)
            .child(
                div()
                    .id("new-tab")
                    .px_3()
                    .h_full()
                    .flex()
                    .items_center()
                    .text_color(rgba(self.theme.muted))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(self.theme.hover))
                            .text_color(rgba(self.theme.text))
                    })
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_new_tab_dialog(window, cx);
                    }))
                    .child("+"),
            )
            .child(div().flex_1())
    }

    /// A splitter drag started: hold PTY size syncs in every pane of the
    /// active workspace so the programs never see intermediate widths while
    /// the divider moves. The grid still follows the pane, and the actor
    /// releases the hold on its own after a timeout, so a drag that dies
    /// without a mouse-up cannot leave the PTY size stale.
    fn begin_split_drag(&mut self, cx: &gpui::App) {
        for pane in self.panes.values() {
            pane.view.read(cx).session.hold_pty(true);
        }
    }

    /// A splitter drag ended: release the PTY holds so each pane flushes its
    /// settled size immediately instead of waiting for the settle window.
    fn end_split_drag(&mut self, cx: &gpui::App) {
        for pane in self.panes.values() {
            pane.view.read(cx).session.hold_pty(false);
        }
    }

    pub(super) fn render_node(
        &self,
        tab_id: &str,
        node: &PaneNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf { pane_id } => self.render_pane(tab_id, pane_id, window, cx),
            PaneNode::Split {
                split_id,
                direction,
                ratio,
                first,
                second,
            } => {
                let first_el = self.render_node(tab_id, first, window, cx);
                let second_el = self.render_node(tab_id, second, window, cx);
                let entity = cx.entity();
                let drag_theme = self.theme.clone();
                let drag = SplitDrag {
                    tab_id: tab_id.to_string(),
                    split_id: split_id.clone(),
                };
                let reset_entity = entity.clone();
                let reset_tab = tab_id.to_string();
                let reset_split = split_id.clone();
                // The visible divider is a 1px line; the grab area is a wider
                // transparent overlay painted after both panes, so the mouse
                // can grab it from either side without stealing layout space.
                let group_name = SharedString::from(format!("split-handle-{split_id}"));
                let handle = div()
                    .id(SharedString::from(format!("split-{split_id}")))
                    // The grab area overlaps the neighbouring pane; occlude so
                    // its clicks never reach that pane's terminal (which would
                    // start a selection and move the shell caret).
                    .occlude()
                    .group(group_name.clone())
                    .cursor(match direction {
                        SplitDirection::Row => CursorStyle::ResizeLeftRight,
                        SplitDirection::Column => CursorStyle::ResizeUpDown,
                    })
                    .on_click(move |event, _window, cx| {
                        let is_double = matches!(
                            event,
                            ClickEvent::Mouse(MouseClickEvent { down, .. })
                                if down.click_count >= 2
                        );
                        if is_double {
                            let _ = reset_entity.update(cx, |this, cx| {
                                this.layout.set_ratio(&reset_tab, &reset_split, 0.5);
                                this.persist_layouts(cx);
                                cx.notify();
                            });
                        }
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.persist_layouts(cx);
                            this.end_split_drag(cx);
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.persist_layouts(cx);
                            this.end_split_drag(cx);
                            cx.notify();
                        }),
                    )
                    .on_drag(drag, {
                        let hold_entity = entity.clone();
                        move |_value, _point, _window, cx| {
                            // Hold every pane's PTY sync while the divider is
                            // dragged, so the programs never re-render at
                            // intermediate widths (see docs/RESIZE.md).
                            let _ = hold_entity.update(cx, |this, cx| {
                                this.begin_split_drag(cx);
                            });
                            cx.new(|_| DragGhost {
                                theme: drag_theme.clone(),
                            })
                        }
                    });
                let container = match direction {
                    SplitDirection::Row => div()
                        .relative()
                        .flex()
                        .flex_row()
                        .size_full()
                        .child(
                            div()
                                .w(relative(*ratio))
                                .h_full()
                                .overflow_hidden()
                                .child(first_el),
                        )
                        .child(div().w(px(1.0)).h_full())
                        .child(div().flex_1().h_full().overflow_hidden().child(second_el))
                        .child(
                            // The grab area lives on the second pane's side so
                            // it never covers the first pane's terminal
                            // scrollbar at the right edge.
                            handle
                                .absolute()
                                .top_0()
                                .left(relative(*ratio))
                                .w(px(SPLITTER_GRAB_WIDTH))
                                .h_full()
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .w(px(SPLITTER_WIDTH))
                                        .h_full()
                                        .bg(rgba(self.theme.border_strong))
                                        .group_hover(group_name, |style| {
                                            style.bg(rgba(self.theme.accent_border))
                                        }),
                                ),
                        ),
                    SplitDirection::Column => div()
                        .relative()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(
                            div()
                                .h(relative(*ratio))
                                .w_full()
                                .overflow_hidden()
                                .child(first_el),
                        )
                        .child(div().w_full().h(px(1.0)))
                        .child(div().flex_1().w_full().overflow_hidden().child(second_el))
                        .child(
                            // Same as the row split: grab inside the second
                            // pane, away from the first pane's scrollbar.
                            handle
                                .absolute()
                                .top(relative(*ratio))
                                .left_0()
                                .w_full()
                                .h(px(SPLITTER_GRAB_WIDTH))
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .w_full()
                                        .h(px(SPLITTER_WIDTH))
                                        .bg(rgba(self.theme.border_strong))
                                        .group_hover(group_name, |style| {
                                            style.bg(rgba(self.theme.accent_border))
                                        }),
                                ),
                        ),
                };
                let split_direction = *direction;
                let listen_split_id = split_id.clone();
                container
                    .on_drag_move::<SplitDrag>(move |event, _window, cx| {
                        let drag = event.drag(cx).clone();
                        if drag.split_id != listen_split_id {
                            return;
                        }
                        let ratio = match split_direction {
                            SplitDirection::Row => {
                                (event.event.position.x - event.bounds.origin.x)
                                    / event.bounds.size.width
                            }
                            SplitDirection::Column => {
                                (event.event.position.y - event.bounds.origin.y)
                                    / event.bounds.size.height
                            }
                        };
                        let _ = entity.update(cx, |this, cx| {
                            this.layout.set_ratio(&drag.tab_id, &drag.split_id, ratio);
                            cx.notify();
                        });
                    })
                    .into_any_element()
            }
        }
    }

    pub(super) fn render_pane(
        &self,
        tab_id: &str,
        pane_id: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pane) = self.panes.get(pane_id) else {
            if self.pending_panes.contains(pane_id) {
                // Keep the split's header height so the neighbouring live
                // pane does not jump when the session lands.
                let message = self.tr("connecting…", "连接中…");
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(27.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .bg(rgba(self.theme.tab_active_bg))
                            .border_b_1()
                            .border_color(rgba(self.theme.border))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(self.theme.muted))
                                    .child(message.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_grow()
                            .flex_shrink()
                            .flex_basis(px(0.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(message),
                    )
                    .into_any_element();
            }
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgba(self.theme.muted))
                .child(self.tr("pane unavailable", "窗格不可用"))
                .into_any_element();
        };
        let active = self
            .layout
            .tab(tab_id)
            .and_then(|tab| tab.active_pane.as_deref())
            == Some(pane_id);
        let zoomed = self
            .layout
            .tab(tab_id)
            .is_some_and(|tab| tab.zoomed_pane() == Some(pane_id));
        // A dragged pane header is over this pane: releasing swaps the two.
        // The drag check keeps a target that outlived its drag (a release
        // over the splitter, which occludes the pane) from painting a hint.
        let is_drag_target =
            cx.has_active_drag() && self.pane_drag_target.as_deref() == Some(pane_id);
        // A single-pane tab is already full-area, so the button is inert.
        let can_zoom = self.layout.tab(tab_id).is_some_and(|tab| tab.can_zoom());
        let zoom_color = if zoomed {
            self.theme.accent
        } else if can_zoom {
            self.theme.muted
        } else {
            self.theme.border_strong
        };
        // The header stays a shell label: agent names/status live in the
        // sidebar, and the host is already in the status bar. A user rename
        // still wins so double-click rename remains visible. Rename starts
        // from the label that is on screen (`bash`), not from the generated
        // `user@host` title behind it.
        let title_for_label = self.pane_header_label(pane);
        let title_for_rename = title_for_label.clone();
        let view = pane.view.clone();
        let tab_id_owned = tab_id.to_string();
        let pane_id_owned = pane_id.to_string();
        let pane_id_close = pane_id.to_string();
        let pane_id_rename = pane_id.to_string();
        let pane_id_for_menu = pane_id.to_string();
        let tab_id_for_menu = tab_id.to_string();
        // The title row's empty middle is the drag handle: the name and the
        // zoom/split/close buttons keep their own click behaviour.
        let drag_payload = PaneDrag {
            tab_id: tab_id.to_string(),
            pane_id: pane_id.to_string(),
            label: SharedString::from(title_for_label.clone()),
        };
        let drag_ghost_hint =
            SharedString::from(self.tr("Drop it on another pane", "拖到另一个窗格上"));
        let drag_theme = self.theme.clone();
        let drag_entity = cx.entity().downgrade();

        let header = div()
            .id(SharedString::from(format!("pane-header-{pane_id}")))
            .h(px(27.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgba(if is_drag_target {
                self.theme.accent_bg
            } else if active {
                self.theme.tab_active_bg
            } else {
                self.theme.tab_inactive_bg
            }))
            .border_b_1()
            .border_color(rgba(if is_drag_target {
                self.theme.accent_border
            } else {
                self.theme.border
            }))
            // No pointer cursor on the header itself: it would be painted
            // after the children and override the drag handle's grab cursor
            // (and the cursor the drag uses while moving). The label keeps it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, window, cx| {
                    this.activate_pane(&tab_id_owned, &pane_id_owned, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_context_menu(
                        ContextMenuTarget::Pane {
                            tab_id: tab_id_for_menu.clone(),
                            pane_id: pane_id_for_menu.clone(),
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(move |this, event, window, cx| {
                let is_double = matches!(
                    event,
                    ClickEvent::Mouse(MouseClickEvent { down, .. })
                        if down.click_count >= 2
                );
                if is_double {
                    this.begin_rename(
                        RenameTarget::Pane(pane_id_rename.clone()),
                        &title_for_rename,
                        window,
                        cx,
                    );
                }
            }))
            .child(
                div()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(rgba(if active {
                        self.theme.text
                    } else {
                        self.theme.muted
                    }))
                    .child(title_for_label),
            )
            .child(
                // Pressing the empty part of the title row and moving swaps
                // this pane with the pane it is dropped on. It is a separate
                // element from the header so the name (double-click rename)
                // and the four buttons below keep their own interactions; a
                // click still activates the pane through the header.
                div()
                    .id(SharedString::from(format!("pane-drag-{pane_id}")))
                    .flex_1()
                    .h_full()
                    .cursor(CursorStyle::OpenHand)
                    .on_drag(drag_payload, move |drag, _offset, _window, cx| {
                        // A stale target from the previous drag must not paint
                        // a hint before the pointer has moved.
                        let _ =
                            drag_entity.update(cx, |this, cx| this.set_pane_drag_target(None, cx));
                        let label = drag.label.clone();
                        let hint = drag_ghost_hint.clone();
                        cx.new(|_| PaneDragGhost {
                            label,
                            hint,
                            theme: drag_theme.clone(),
                        })
                    }),
            )
            .child(
                // Zoom sits left of the split buttons: it only changes how the
                // pane area is painted, never the session or the split tree.
                // With a single pane it is disabled, since that pane already
                // fills the tab.
                div()
                    .id(SharedString::from(format!("zoom-pane-{pane_id}")))
                    // Same box as the split buttons (their `text_xs` line box),
                    // so the four header buttons line up and are equally easy
                    // to click; the glyph is centred in it.
                    .w(px(19.0))
                    .h(px(19.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    // Zoom only changes the painting; it must not run the
                    // header's activation (which refreshes the FILES/GIT
                    // panels with blocking subprocesses) on the way down.
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if can_zoom {
                            cx.stop_propagation();
                        }
                    })
                    .when(can_zoom, |this| this.cursor_pointer())
                    .when(can_zoom, |this| {
                        this.hover(|style| style.bg(rgba(self.theme.hover_strong)))
                    })
                    .on_click(cx.listener({
                        let tab_id = tab_id.to_string();
                        let pane_id = pane_id.to_string();
                        move |this, _event, _window, cx| {
                            // Keep a fast double click from reaching the
                            // header's rename-on-double-click handler.
                            cx.stop_propagation();
                            this.toggle_pane_zoom(&tab_id, &pane_id, cx);
                        }
                    }))
                    .child(zoom_icon(zoom_color)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("split-row-{pane_id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .hover(|style| {
                        style
                            .bg(rgba(self.theme.hover_strong))
                            .text_color(rgba(self.theme.text))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let tab_id = tab_id.to_string();
                        let pane_id = pane_id.to_string();
                        move |this, _event, window, cx| {
                            this.split_pane(
                                tab_id.clone(),
                                pane_id.clone(),
                                SplitDirection::Row,
                                window,
                                cx,
                            );
                        }
                    }))
                    .child("◫"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("split-col-{pane_id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .hover(|style| {
                        style
                            .bg(rgba(self.theme.hover_strong))
                            .text_color(rgba(self.theme.text))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let tab_id = tab_id.to_string();
                        let pane_id = pane_id.to_string();
                        move |this, _event, window, cx| {
                            this.split_pane(
                                tab_id.clone(),
                                pane_id.clone(),
                                SplitDirection::Column,
                                window,
                                cx,
                            );
                        }
                    }))
                    .child("⬓"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("close-pane-{pane_id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .hover(|style| {
                        style
                            .bg(rgba(self.theme.hover_strong))
                            .text_color(rgba(self.theme.text))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.close_pane(&pane_id_close, cx);
                    }))
                    .child("×"),
            );

        // Dropping a file from FILES/GIT hands its path to this shell/agent.
        let drop_view = cx.entity().downgrade();
        let drop_tab_id = tab_id.to_string();
        let drop_pane_id = pane_id.to_string();

        // The pane a dragged header is over becomes the swap target. Each
        // pane judges by its own bounds, so exactly one of them answers yes
        // and moving off every pane clears the hint.
        let move_entity = cx.entity().downgrade();
        let move_tab_id = tab_id.to_string();
        let move_pane_id = pane_id.to_string();
        // A drop lands on the pane under the pointer, whatever element of it
        // the pointer is over.
        let swap_pane_id = pane_id.to_string();
        let swap_hint = SharedString::from(self.tr("Release to swap", "松开可交换位置"));
        let relative = div().relative();

        relative
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_drop::<FileDrag>(move |drag, window, cx| {
                let _ = drop_view.update(cx, |this, cx| {
                    this.insert_dropped_paths(&drop_tab_id, &drop_pane_id, drag.clone(), window, cx)
                });
            })
            .on_drag_move::<PaneDrag>(move |event, _window, cx| {
                let (drag_tab, drag_pane) = {
                    let drag = event.drag(cx);
                    (drag.tab_id.clone(), drag.pane_id.clone())
                };
                let over_this_pane = Self::pane_is_drag_target(
                    event.event.position,
                    event.bounds,
                    &drag_tab,
                    &drag_pane,
                    &move_tab_id,
                    &move_pane_id,
                );
                let target = over_this_pane.then(|| move_pane_id.clone());
                let _ = move_entity.update(cx, |this, cx| this.set_pane_drag_target(target, cx));
            })
            .on_drop(cx.listener(move |this, drag: &PaneDrag, window, cx| {
                this.drop_pane_drag(drag, &swap_pane_id, window, cx);
            }))
            .child(header)
            .child(
                div()
                    .flex_grow()
                    .flex_shrink()
                    .flex_basis(px(0.0))
                    .overflow_hidden()
                    .child(view),
            )
            .when(is_drag_target, |this| {
                // Painted over the terminal only while this pane is the drop
                // target; it carries no listener, so it cannot eat input.
                this.child(
                    div()
                        .absolute()
                        .bottom(px(14.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .bg(rgba(self.theme.panel_alt))
                                .border_1()
                                .border_color(rgba(self.theme.accent_border))
                                .text_xs()
                                .text_color(rgba(self.theme.text))
                                .child(swap_hint),
                        ),
                )
            })
            .into_any_element()
    }

    /// Pane headers name the shell (`bash`, `fish`, `PowerShell 7`, …) instead
    /// of repeating the host. A manual pane rename still takes precedence.
    pub(super) fn pane_header_label(&self, pane: &PaneRuntime) -> String {
        let default_title = match pane.kind {
            SessionKind::Local => pane.session.label().to_string(),
            SessionKind::Ssh => pane
                .ssh_control
                .as_ref()
                .map(|control| control.config().label())
                .unwrap_or_default(),
        };
        if !default_title.is_empty() && !is_generated_pane_title(&pane.title, &default_title) {
            return pane.title.clone();
        }
        match pane.kind {
            SessionKind::Local => pane.session.label().to_string(),
            SessionKind::Ssh => self
                .remote
                .as_ref()
                .map(|remote| remote.shell.clone())
                .unwrap_or_else(|| "ssh".to_string()),
        }
    }

    pub(super) fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let size = self
            .layout
            .active()
            .and_then(|tab| tab.active_pane.as_deref())
            .and_then(|pane_id| self.panes.get(pane_id))
            .and_then(|pane| {
                pane.view
                    .read(cx)
                    .frame
                    .as_ref()
                    .map(|frame| format!("{}×{}", frame.cols, frame.rows))
            })
            .unwrap_or_else(|| "—".to_string());
        let ssh_label = self
            .layout
            .active()
            .and_then(|tab| tab.active_pane.as_deref())
            .and_then(|pane_id| self.panes.get(pane_id))
            .and_then(|pane| pane.ssh_control.as_ref())
            .map(|control| control.config().label())
            .or_else(|| {
                self.remote
                    .as_ref()
                    .map(|remote| format!("{}@{}", remote.user, remote.host))
            });
        let encoding_label = self
            .active_file()
            .filter(|file| !file.binary && file.diff.is_none())
            .map(|file| {
                format!(
                    "{} · {}",
                    file.encoding.label(),
                    match file.eol {
                        LineEnding::Lf => "LF",
                        LineEnding::Crlf => "CRLF",
                        LineEnding::Cr => "CR",
                    }
                )
            });
        let settings_tooltip = vec![self.tr("Settings", "设置"), "Ctrl+,".to_string()];

        div()
            .h(px(26.0))
            .flex_shrink_0()
            .relative()
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(rgba(self.theme.panel))
            .border_t_1()
            .border_color(rgba(self.theme.border))
            .text_xs()
            .text_color(rgba(self.theme.muted))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("status-settings")
                            .w(px(22.0))
                            .h(px(18.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .text_color(rgba(self.theme.muted))
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .bg(rgba(self.theme.hover))
                                    .text_color(rgba(self.theme.text))
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.open_settings(cx);
                            }))
                            .tooltip({
                                let theme = self.theme.clone();
                                move |_window, cx| {
                                    let lines = settings_tooltip.clone();
                                    cx.new(|_| TextTooltip::new(theme.clone(), lines)).into()
                                }
                            })
                            .child("⚙"),
                    )
                    .child(
                        div()
                            .w(px(1.0))
                            .h(px(13.0))
                            .mx_1()
                            .bg(rgba(self.theme.border)),
                    )
                    .child(
                        div()
                            .id("status-ssh")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(self.theme.hover)))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.open_ssh_picker(cx);
                            }))
                            .child(
                                div()
                                    .text_color(rgba(if ssh_label.is_some() {
                                        self.theme.accent
                                    } else {
                                        self.theme.muted
                                    }))
                                    .child("⇄"),
                            )
                            .child(
                                div()
                                    .max_w(px(190.0))
                                    .overflow_hidden()
                                    .text_color(rgba(if ssh_label.is_some() {
                                        self.theme.text
                                    } else {
                                        self.theme.muted
                                    }))
                                    .child(ssh_label.unwrap_or_else(|| "SSH".to_string())),
                            ),
                    ),
            )
            .child(div().child(size))
            .child(div().flex_1())
            .when_some(encoding_label, |this, label| this.child(div().child(label)))
            .when(self.prefix_active, |this| {
                this.child(
                    div()
                        .text_color(rgba(self.theme.accent))
                        .child("PREFIX  % split · \" split down · x close · c tab"),
                )
            })
            .child(
                div()
                    .text_color(rgba(self.theme.dim))
                    .child(format!("v{} · gpui", cob_brand::VERSION)),
            )
    }

    /// Back / forward buttons that float in the middle of the title bar. The
    /// mouse equivalent of Alt+Left / Alt+Right: greyed out and inert until the
    /// jump history has somewhere to go.
    pub(super) fn titlebar_nav_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        enabled: bool,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .w(px(TITLEBAR_NAV_BUTTON))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_sm()
            .text_color(rgba(if enabled {
                self.theme.text_secondary
            } else {
                self.theme.disabled
            }))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(self.theme.hover_strong))
                            .text_color(rgba(self.theme.text))
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if forward {
                            this.navigate_forward(cx);
                        } else {
                            this.navigate_back(cx);
                        }
                    }))
            })
            .child(glyph)
            .into_any_element()
    }

    pub(super) fn titlebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let maximized = window.is_maximized();
        let button = |id: &'static str,
                      glyph: &'static str,
                      area: WindowControlArea,
                      danger: bool|
         -> AnyElement {
            div()
                .id(id)
                .w(px(44.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(if danger {
                    self.theme.muted
                } else {
                    self.theme.text_secondary
                }))
                .cursor_pointer()
                .hover(move |style| {
                    if danger {
                        style
                            .bg(rgba(self.theme.danger_bg))
                            .text_color(rgba(self.theme.danger))
                    } else {
                        style.bg(rgba(self.theme.hover_strong))
                    }
                })
                .window_control_area(area)
                .child(glyph)
                .into_any_element()
        };
        let can_back = !self.nav.back.is_empty();
        let can_forward = !self.nav.forward.is_empty();
        // The jump buttons sit at the exact centre of the window. The title bar
        // is split into two drag regions around them instead of one full-width
        // region: Windows treats a "drag" hitbox as the caption, which would
        // swallow the button clicks and turn a double click into maximise. The
        // left region is as wide as the centre plus the right region so the
        // buttons land on the window's vertical centre line.
        let (window_width, _) = logical_window_size(window);
        let nav_width = TITLEBAR_NAV_BUTTON * 2.0 + TITLEBAR_NAV_GAP;
        let left_width = ((window_width - nav_width) / 2.0).max(0.0);

        div()
            .h(px(TITLEBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgba(self.theme.panel))
            .border_b_1()
            .border_color(rgba(self.theme.border))
            .child(
                div()
                    .id("titlebar-drag")
                    .w(px(left_width))
                    .flex_shrink_0()
                    .h_full()
                    .pl_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .window_control_area(WindowControlArea::Drag)
                    .child(img(TITLEBAR_LOGO.clone()).flex_shrink_0().size(px(16.0)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgba(self.theme.text))
                            .child(cob_brand::NAME),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(TITLEBAR_NAV_GAP))
                    .flex_shrink_0()
                    .child(self.titlebar_nav_button("titlebar-back", "←", can_back, false, cx))
                    .child(self.titlebar_nav_button(
                        "titlebar-forward",
                        "→",
                        can_forward,
                        true,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("titlebar-drag-right")
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(button("titlebar-min", "—", WindowControlArea::Min, false))
            .child(button(
                "titlebar-max",
                if maximized { "❐" } else { "□" },
                WindowControlArea::Max,
                false,
            ))
            .child(button(
                "titlebar-close",
                "×",
                WindowControlArea::Close,
                true,
            ))
            .into_any_element()
    }
}

/// The pane zoom glyph: four corner brackets. It is drawn from bordered boxes
/// instead of a font character so it matches in every UI font and theme. Its
/// 10 px frame is the size the split glyphs render at next to it.
fn zoom_icon(color: u32) -> gpui::Div {
    let corner = |top: bool, bottom: bool, left: bool, right: bool| {
        let mut corner = div().absolute().size(px(3.5)).border_color(rgba(color));
        if top {
            corner = corner.top_0().border_t(px(1.0));
        }
        if bottom {
            corner = corner.bottom_0().border_b(px(1.0));
        }
        if left {
            corner = corner.left_0().border_l(px(1.0));
        }
        if right {
            corner = corner.right_0().border_r(px(1.0));
        }
        corner
    };
    div()
        .relative()
        .size(px(10.0))
        .child(corner(true, false, true, false))
        .child(corner(true, false, false, true))
        .child(corner(false, true, true, false))
        .child(corner(false, true, false, true))
}

/// `unique_title` appends ` #2`, ` #3`, … when several panes share a default
/// title. Those are machine-generated, not user renames.
fn is_generated_pane_title(title: &str, default: &str) -> bool {
    if title == default {
        return true;
    }
    let Some(rest) = title.strip_prefix(default) else {
        return false;
    };
    // The generated suffix is always " #<n>". Requiring the `#` keeps a user
    // rename such as "bash 2" visible instead of being mistaken for "#2".
    let Some(rest) = rest.strip_prefix(" #") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_pane_titles_are_not_user_renames() {
        assert!(is_generated_pane_title("PowerShell", "PowerShell"));
        assert!(is_generated_pane_title("PowerShell #2", "PowerShell"));
        assert!(is_generated_pane_title("PowerShell #12", "PowerShell"));
        assert!(!is_generated_pane_title("my shell", "PowerShell"));
        assert!(!is_generated_pane_title("PowerShell #", "PowerShell"));
        // A name the user typed that happens to end in digits is not a
        // generated suffix, with or without a space.
        assert!(!is_generated_pane_title("PowerShell2", "PowerShell"));
        assert!(!is_generated_pane_title("bash2", "bash"));
        assert!(!is_generated_pane_title("PowerShell 12", "PowerShell"));
        assert!(!is_generated_pane_title("bash 2", "bash"));
        assert!(!is_generated_pane_title("PowerShell #2x", "PowerShell"));
    }
}
