//! Right dock container: FILES / SEARCH / GIT tab switching and body.
//!
//! Child module of `app`. The dock body lives here; each tab renders from its
//! own module (`files`, `search`, `scm`).

use super::*;

impl CobDeckApp {
    /// Show `tab` in the right dock, or hide the dock when that tab is already
    /// showing. The rail buttons, the command palette and the shortcut all go
    /// through here: the palette used to flip `show_dock` only, revealing
    /// whichever tab happened to be selected instead of the one it named.
    pub(super) fn toggle_dock_tab(&mut self, tab: DockTab, cx: &mut Context<Self>) {
        if self.show_dock && self.dock_tab == tab {
            self.show_dock = false;
        } else {
            self.show_dock = true;
            self.dock_tab = tab;
            if tab == DockTab::Git {
                self.refresh_git(cx);
            }
        }
        if tab != DockTab::Files || !self.show_dock {
            // Leaving FILES must not keep an invisible inline editor swallowing
            // keystrokes.
            self.inline_file_edit = None;
        }
        cx.notify();
    }

    /// Show `tab` without toggling it off (command palette actions).
    pub(super) fn show_dock_tab(&mut self, tab: DockTab, cx: &mut Context<Self>) {
        self.show_dock = true;
        self.dock_tab = tab;
        if tab != DockTab::Files {
            self.inline_file_edit = None;
        }
        if tab == DockTab::Git {
            self.refresh_git(cx);
        }
        cx.notify();
    }

    /// Plain show/hide of the dock (`Ctrl+Shift+E`).
    pub(super) fn toggle_dock_visible(&mut self, cx: &mut Context<Self>) {
        self.show_dock = !self.show_dock;
        if !self.show_dock {
            self.inline_file_edit = None;
        }
        cx.notify();
    }

    pub(super) fn render_dock(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let git_tab_active = self.show_dock && self.dock_tab == DockTab::Git;
        let search_tab_active = self.show_dock && self.dock_tab == DockTab::Search;
        let viewport_width = logical_window_size(window).0;
        let width = self.dock_panel_width(viewport_width);

        // A collapsed dock still reaches this point (the rail is part of the
        // same element), so skip building a body nobody will paint: the FILES
        // tree walks every visible node and the SEARCH/GIT models are
        // flattened per revision.
        let body = if !self.show_dock {
            div().into_any_element()
        } else if git_tab_active {
            self.render_git(cx)
        } else if search_tab_active {
            self.render_search(cx)
        } else if self.is_remote() || self.active_remote_ref().is_some() {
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
                                if !this.finish_inline_file_edit(window, cx) {
                                    return;
                                }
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
                                if !this.finish_inline_file_edit(window, cx) {
                                    return;
                                }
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
                        .when(self.file_tree.explorer.is_empty(), |this| {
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
                .child(body)
        });

        let resizer = self
            .show_dock
            .then(|| div().w(px(SPLITTER_WIDTH)).h_full().flex_shrink_0());
        // Painted after the dock panel and extending into it, so the grab
        // area never overlaps the terminal scrollbar on the left.
        let resizer_handle = self.show_dock.then(|| {
            let group = SharedString::from("dock-splitter");
            div()
                .id("dock-resizer")
                // The strip extends into the dock body; block clicks from
                // reaching the file tree / search / Git rows underneath.
                .occlude()
                .group(group.clone())
                .absolute()
                .top_0()
                .left_0()
                .w(px(SPLITTER_GRAB_WIDTH))
                .h_full()
                .cursor(CursorStyle::ResizeLeftRight)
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
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(px(SPLITTER_WIDTH))
                        .h_full()
                        .bg(rgba(theme::border_strong()))
                        .group_hover(group, |style| style.bg(rgba(theme::accent_border()))),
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
                    this.toggle_dock_tab(tab, cx);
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
            .w(px(DOCK_RAIL_WIDTH
                + if self.show_dock {
                    width + SPLITTER_WIDTH
                } else {
                    0.0
                }))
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
            .children(resizer_handle)
            .into_any_element()
    }
}
