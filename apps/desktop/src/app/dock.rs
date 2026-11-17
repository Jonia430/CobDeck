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
                self.refresh_git_visible_async(cx);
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
            self.refresh_git_visible_async(cx);
        }
        cx.notify();
    }

    /// Plain show/hide of the dock (`Ctrl+Shift+E`).
    pub(super) fn toggle_dock_visible(&mut self, cx: &mut Context<Self>) {
        self.show_dock = !self.show_dock;
        if !self.show_dock {
            self.inline_file_edit = None;
        } else if self.dock_tab == DockTab::Git {
            // Activation only fetches branch/log/stash while the GIT panel is
            // visible, so revealing it has to refresh them here.
            self.refresh_git_visible_async(cx);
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
        } else {
            self.render_files(width, cx)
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
                .bg(self.chrome_bg(self.theme.panel))
                .on_drag_move::<DockResizeDrag>(cx.listener(
                    |this, event: &gpui::DragMoveEvent<DockResizeDrag>, window, cx| {
                        let width = f32::from(event.bounds.right() - event.event.position.x);
                        let max = this.dock_width_max(logical_window_size(window).0);
                        let width = width.clamp(240.0, max);
                        // Clamped moves change nothing; do not repaint for them.
                        if width != this.settings.dock_width {
                            this.settings.dock_width = width;
                            let message_width = (width - 16.0).max(120.0);
                            this.git_message
                                .update(cx, |field, cx| field.set_wrap_width(message_width, cx));
                            cx.notify();
                        }
                    },
                ))
                .child(body)
        });

        let resizer = self.show_dock.then(|| {
            div()
                .relative()
                .w(px(SPLITTER_WIDTH))
                .h_full()
                .flex_shrink_0()
                // The seam fills its 1px layout column, and its base is painted
                // one pixel wider on both sides: GPUI can leave a
                // one-device-pixel crack between adjacent flex items at
                // fractional scaling, and the window is composited over the
                // desktop while the material is on, so a crack would be a
                // see-through slit. The well (painted before this seam) and the
                // dock panel (painted after it) hide the overlap.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(-SPLITTER_WIDTH))
                        .w(px(SPLITTER_WIDTH * 3.0))
                        .h_full()
                        .bg(self.splitter_bg()),
                )
        });
        let drag_theme = self.theme.clone();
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
                .on_drag(DockResizeDrag, move |_, _, _, cx| {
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
                        .left_0()
                        .w(px(SPLITTER_WIDTH))
                        .h_full()
                        // No idle divider line: the seam is only the boundary
                        // between two surfaces. The accent line appears while
                        // the splitter is hovered, which keeps the drag target
                        // discoverable without drawing a line across the
                        // content.
                        .group_hover(group, |style| style.bg(rgba(self.theme.accent_border))),
                )
        });

        let rail_button = |id: &'static str,
                           glyph: &'static str,
                           label: &'static str,
                           active: bool,
                           tab: DockTab,
                           cx: &mut Context<Self>| {
            kit::rail_button(
                div()
                    .id(id)
                    .w(px(38.0))
                    .h(px(42.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_0p5(),
                &self.theme,
                active,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.toggle_dock_tab(tab, cx);
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(if active {
                        self.theme.accent
                    } else {
                        self.theme.muted
                    }))
                    .child(glyph),
            )
            .child(
                div()
                    // The rail is 46 px wide with a 38 px button: "Search" at
                    // 12 px wraps its last letter onto a second line. Every
                    // rail label uses 9 px and never wraps.
                    .whitespace_nowrap()
                    .text_size(px(9.0))
                    .text_color(rgba(if active {
                        self.theme.text
                    } else {
                        self.theme.muted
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
        let git_button = rail_button("rail-git", "⑂", "Git", git_active, DockTab::Git, cx);

        // Application actions sit below the workspace tools, separated by a
        // hairline. The rail is the only chrome that is always on screen
        // (`Ctrl+Shift+B` hides the sidebar and the dock panel can close), so
        // Settings and SSH live here instead of in a status bar.
        let app_rail_button = |id: &'static str,
                               glyph: &'static str,
                               label: &'static str,
                               tooltip_lines: Vec<String>,
                               remote_dot: bool| {
            kit::rail_button(
                div()
                    .id(id)
                    .w(px(38.0))
                    .h(px(42.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_0p5(),
                &self.theme,
                false,
            )
            .tooltip({
                let theme = self.theme.clone();
                move |_window, cx| {
                    let lines = tooltip_lines.clone();
                    cx.new(|_| TextTooltip::new(theme.clone(), lines)).into()
                }
            })
            .child(
                div()
                    .relative()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(self.theme.muted))
                            .child(glyph),
                    )
                    .when(remote_dot, |this| {
                        // A remote window is a safety boundary (do not type
                        // into production by accident), so the SSH entry marks
                        // it even when the cursor is elsewhere.
                        this.child(
                            div()
                                .absolute()
                                .top(px(-1.0))
                                .right(px(-3.0))
                                .size(px(4.0))
                                .rounded_full()
                                .bg(rgba(self.theme.accent)),
                        )
                    }),
            )
            .child(
                div()
                    // The rail is 46 px wide and the button 38: "Settings" at
                    // 10 px wraps onto two lines, so the application labels use
                    // 9 px and never wrap.
                    .whitespace_nowrap()
                    .text_size(px(9.0))
                    .text_color(rgba(self.theme.muted))
                    .child(label),
            )
        };

        let settings_button = app_rail_button(
            "rail-settings",
            "⚙",
            self.tr("Settings", "设置"),
            vec![
                self.tr("Settings", "设置").to_string(),
                "Ctrl+,".to_string(),
            ],
            false,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.open_settings(cx);
        }));
        let ssh_host = self.remote.as_ref().map(|remote| remote.config.label());
        let ssh_tooltip = match &ssh_host {
            Some(host) => vec![
                host.clone(),
                self.tr("Open local window…", "打开本地窗口…").to_string(),
            ],
            None => vec![self.tr("Connect to a host…", "连接远程主机…").to_string()],
        };
        let ssh_button = app_rail_button("rail-ssh", "⇄", "SSH", ssh_tooltip, ssh_host.is_some())
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.open_ssh_picker(cx);
            }));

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
                    .bg(self.chrome_bg(self.theme.panel))
                    .border_l_1()
                    .border_color(rgba(self.theme.border))
                    .child(files_button)
                    .child(search_button)
                    .child(git_button)
                    .child(div().flex_1())
                    .child(
                        div()
                            .w(px(20.0))
                            .h(px(1.0))
                            .mt(px(12.0))
                            .mb(px(8.0))
                            .bg(rgba(self.theme.separator)),
                    )
                    .child(settings_button)
                    .child(ssh_button),
            )
            .children(resizer_handle)
            .into_any_element()
    }
}
