//! Right dock container: FILES / SEARCH / GIT tab switching and body.
//!
//! Child module of `app`. The dock body lives here; each tab renders from its
//! own module (`files`, `search`, `scm`).

use super::*;

impl CobDeckApp {
    pub(super) fn render_dock(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let git_tab_active = self.show_dock && self.dock_tab == DockTab::Git;
        let search_tab_active = self.show_dock && self.dock_tab == DockTab::Search;
        let viewport_width = logical_window_size(window).0;
        let width = self.dock_panel_width(viewport_width);
        let searching = !self.file_search.query.is_empty();

        let body = if git_tab_active {
            self.render_git(cx)
        } else if search_tab_active {
            self.render_search(cx)
        } else if searching {
            self.render_file_search(cx)
        } else if self.active_remote().is_some() {
            self.render_remote_files(cx)
        } else {
            let root = self
                .workspaces
                .active_root()
                .map(|root| display_path(&root))
                .unwrap_or_else(|| "no workspace".to_string());
            div()
                .flex_1()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_b_1()
                        .border_color(rgba(theme::border()))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_context_menu(
                                    ContextMenuTarget::Files {
                                        remote: false,
                                        target: None,
                                    },
                                    f32::from(event.position.x),
                                    f32::from(event.position.y),
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .on_drop::<FileDrag>({
                            let view = cx.entity().downgrade();
                            move |drag, window, cx| {
                                let copy =
                                    window.modifiers().control || window.modifiers().platform;
                                let _ = view.update(cx, |this, cx| {
                                    this.handle_file_drop(drag.clone(), None, false, copy, cx)
                                });
                            }
                        })
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_xs()
                                .text_color(rgba(theme::faint()))
                                .child(root),
                        ),
                )
                .child(self.tree_filter_bar(cx))
                .child(
                    div()
                        .id("file-tree-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .flex()
                        .flex_col()
                        .track_focus(&self.files_focus)
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_context_menu(
                                    ContextMenuTarget::Files {
                                        remote: false,
                                        target: None,
                                    },
                                    f32::from(event.position.x),
                                    f32::from(event.position.y),
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .child(self.file_list_view(false, cx))
                        .when(self.file_tree.explorer.nodes.is_empty(), |this| {
                            this.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(self.tr("empty folder", "空目录")),
                            )
                        })
                        .when(self.file_tree.error.is_some(), |this| {
                            this.child(
                                div()
                                    .p_2()
                                    .text_xs()
                                    .text_color(rgba(theme::danger()))
                                    .child(self.file_tree.error.clone().unwrap_or_default()),
                            )
                        }),
                )
                .into_any_element()
        };

        let files_active = self.show_dock && self.dock_tab == DockTab::Files;
        let git_active = self.show_dock && self.dock_tab == DockTab::Git;
        let panel = self.show_dock.then(|| {
            div()
                .id("dock-panel")
                .relative()
                .w(px(width))
                .h_full()
                .flex()
                .flex_col()
                .bg(rgba(theme::panel()))
                .on_drag_move::<DockResizeDrag>(cx.listener(
                    |this, event: &gpui::DragMoveEvent<DockResizeDrag>, window, cx| {
                        let width = f32::from(event.bounds.right() - event.event.position.x);
                        let max = this.dock_width_max(logical_window_size(window).0);
                        this.settings.dock_width = width.clamp(240.0, max);
                        let message_width = (this.settings.dock_width - 16.0).max(120.0);
                        this.git_message
                            .update(cx, |field, cx| field.set_wrap_width(message_width, cx));
                        cx.notify();
                    },
                ))
                .child(
                    div()
                        .h(px(38.0))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_b_1()
                        .border_color(rgba(theme::border()))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgba(theme::text()))
                                .child(if git_active {
                                    self.tr("GIT", "GIT")
                                } else if self.dock_tab == DockTab::Search {
                                    self.tr("SEARCH", "搜索")
                                } else {
                                    self.tr("FILES", "文件")
                                }),
                        )
                        .when(!git_active && self.dock_tab != DockTab::Search, |this| {
                            this.child(self.file_search_control(cx))
                        })
                        .when(git_active || self.dock_tab == DockTab::Search, |this| {
                            this.child(div().flex_1())
                        })
                        .child(
                            div()
                                .id("dock-close")
                                .flex_shrink_0()
                                .px_1()
                                .text_xs()
                                .text_color(rgba(theme::muted()))
                                .cursor_pointer()
                                .hover(|style| style.text_color(rgba(theme::text())))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.show_dock = false;
                                    cx.notify();
                                }))
                                .child("×"),
                        ),
                )
                .child(body)
        });

        let resizer = self.show_dock.then(|| {
            div()
                .id("dock-resizer")
                .w(px(6.0))
                .h_full()
                .flex_shrink_0()
                .bg(rgba(theme::selected()))
                .cursor(CursorStyle::ResizeLeftRight)
                .hover(|style| style.bg(rgba(theme::accent_border())))
                .on_drag(DockResizeDrag, |_, _, _, cx| cx.new(|_| DragGhost))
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
        });

        let rail_button = |id: &'static str,
                           glyph: &'static str,
                           label: String,
                           active: bool,
                           tab: DockTab,
                           cx: &mut Context<Self>| {
            div()
                .id(id)
                .w(px(38.0))
                .h(px(42.0))
                .rounded_md()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_0p5()
                .cursor_pointer()
                .when(active, |this| this.bg(rgba(theme::selected())))
                .hover(|style| style.bg(rgba(theme::hover())))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if this.show_dock && this.dock_tab == tab {
                        this.show_dock = false;
                    } else {
                        this.show_dock = true;
                        this.dock_tab = tab;
                        if tab == DockTab::Git {
                            this.refresh_git(cx);
                        }
                    }
                    if tab == DockTab::Git || !this.show_dock {
                        this.inline_file_edit = None;
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgba(if active {
                            theme::accent()
                        } else {
                            theme::muted()
                        }))
                        .child(glyph),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(if active {
                            theme::text()
                        } else {
                            theme::muted()
                        }))
                        .child(label),
                )
        };

        let files_button = rail_button(
            "rail-files",
            "▤",
            self.tr("Files", "文件"),
            files_active,
            DockTab::Files,
            cx,
        );
        let search_button = rail_button(
            "rail-search",
            "⌕",
            self.tr("Search", "搜索"),
            search_tab_active,
            DockTab::Search,
            cx,
        );
        let git_button = rail_button(
            "rail-git",
            "⑂",
            "Git".to_string(),
            git_active,
            DockTab::Git,
            cx,
        );

        div()
            .relative()
            .h_full()
            .w(px(
                DOCK_RAIL_WIDTH + if self.show_dock { width + 6.0 } else { 0.0 }
            ))
            .flex()
            .flex_row()
            .flex_shrink_0()
            .children(resizer)
            .children(panel)
            .child(
                div()
                    .id("dock-rail")
                    .w(px(DOCK_RAIL_WIDTH))
                    .h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .py_2()
                    .bg(rgba(theme::panel()))
                    .border_l_1()
                    .border_color(rgba(theme::border()))
                    .child(files_button)
                    .child(search_button)
                    .child(git_button)
                    .child(div().flex_1()),
            )
            .into_any_element()
    }
}
