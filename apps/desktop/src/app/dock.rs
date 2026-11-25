//! Right dock container: FILES / SEARCH / GIT tab switching and body.
//!
//! Child module of `app`. The dock body lives here; each tab renders from its
//! own module (`files`, `search`, `scm`).

use super::pane_icons::{
    EDIT_PENCIL_ICON, RAIL_FILES_ICON, RAIL_GIT_ICON, RAIL_SEARCH_ICON, RAIL_SETTINGS_ICON,
    SvgPathCommand, svg_path_icon, svg_path_stroke_icon,
};
use super::*;

/// Number of paths reported by Git status. `GitFile` is one entry per changed
/// path, even when both its index and working-tree flags are set.
fn git_changed_file_count(status: Option<&GitStatus>) -> usize {
    status.map_or(0, |status| status.files.len())
}

/// Keep the change badge circular while leaving room for larger repositories.
fn git_change_badge_diameter(count: usize) -> f32 {
    match count.to_string().len() {
        0..=2 => 16.0,
        3 => 20.0,
        _ => 24.0,
    }
}

fn git_change_badge_text_size(count: usize) -> f32 {
    match count.to_string().len() {
        0..=2 => 10.0,
        3 => 9.0,
        _ => 8.0,
    }
}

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
                .child(kit::vline(&self.theme, group).absolute().top_0().left_0())
        });

        // Rail controls are icon-only. Their labels live in hover tooltips so
        // the 46 px rail stays compact without making the functions ambiguous.
        let rail_button = |id: &'static str,
                           icon: &'static [SvgPathCommand],
                           stroke_width: Option<f32>,
                           label: &str,
                           active: bool,
                           tab: DockTab,
                           cx: &mut Context<Self>| {
            let theme = self.theme.clone();
            let tooltip_lines = vec![label.to_string()];
            kit::rail_button(
                div()
                    .id(id)
                    .relative()
                    .w(px(38.0))
                    .h(px(38.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .flex()
                    .items_center()
                    .justify_center(),
                &self.theme,
                active,
            )
            .tooltip(move |_window, cx| {
                cx.new(|_| TextTooltip::new(theme.clone(), tooltip_lines.clone()))
                    .into()
            })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.toggle_dock_tab(tab, cx);
            }))
            .child({
                let color = if active {
                    self.theme.accent
                } else {
                    self.theme.muted
                };
                match stroke_width {
                    Some(stroke_width) => {
                        svg_path_stroke_icon(icon, color, 18.0, stroke_width).into_any_element()
                    }
                    None => svg_path_icon(icon, color, 18.0).into_any_element(),
                }
            })
        };

        // The drawer's entry point sits above FILES. It toggles the drawer
        // open and closed (the pane strip's right edge stays free for the
        // tab `+`); the red dot marks unsaved buffers.
        let editor_drawer_dirty = self.editors.iter().any(|file| file.dirty());
        let editor_button = (self.settings.editor_mode == EditorMode::Drawer
            && !self.editors.is_empty())
        .then(|| {
            kit::rail_button(
                div()
                    .id("rail-editor")
                    .relative()
                    .w(px(38.0))
                    .h(px(38.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .flex()
                    .items_center()
                    .justify_center(),
                &self.theme,
                self.editor_drawer_open,
            )
            .tooltip({
                let theme = self.theme.clone();
                let lines = vec![
                    self.tr("Editor", "编辑器").to_string(),
                    self.tr("Show or hide the drawer", "展开 / 收起抽屉")
                        .to_string(),
                ];
                move |_window, cx| {
                    cx.new(|_| TextTooltip::new(theme.clone(), lines.clone()))
                        .into()
                }
            })
            .on_click(cx.listener(|this, _event, window, cx| {
                this.toggle_editor_drawer(window, cx);
            }))
            .child(svg_path_icon(
                EDIT_PENCIL_ICON,
                if self.editor_drawer_open {
                    self.theme.accent
                } else {
                    self.theme.muted
                },
                18.0,
            ))
            .when(editor_drawer_dirty, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(4.0))
                        .right(px(4.0))
                        .w(px(5.0))
                        .h(px(5.0))
                        .rounded(px(2.5))
                        .bg(rgba(self.theme.danger)),
                )
            })
        });

        let files_button = rail_button(
            "rail-files",
            RAIL_FILES_ICON,
            Some(1.2),
            self.tr("Files", "文件"),
            files_active,
            DockTab::Files,
            cx,
        );
        let search_button = rail_button(
            "rail-search",
            RAIL_SEARCH_ICON,
            None,
            self.tr("Search", "搜索"),
            search_tab_active,
            DockTab::Search,
            cx,
        );
        let git_change_count = git_changed_file_count(self.git_status.as_ref());
        let git_tooltip = if git_change_count > 0 {
            format!(
                "{} · {} {}",
                self.tr("Git", "Git"),
                git_change_count,
                self.tr("changed files", "个文件更改")
            )
        } else {
            self.tr("Git", "Git").to_string()
        };
        let git_button = rail_button(
            "rail-git",
            RAIL_GIT_ICON,
            None,
            &git_tooltip,
            git_active,
            DockTab::Git,
            cx,
        )
        .when(git_change_count > 0, |this| {
            let diameter = git_change_badge_diameter(git_change_count);
            this.child(
                div()
                    .id("rail-git-change-count")
                    .absolute()
                    .top(px(-1.0))
                    .right(px(-1.0))
                    .size(px(diameter))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba(self.theme.info))
                    .text_size(crate::ui::ui_size(git_change_badge_text_size(
                        git_change_count,
                    )))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgba(self.theme.text))
                    .child(git_change_count.to_string()),
            )
        });

        // Application actions sit below the workspace tools, separated by a
        // hairline. The rail is the only chrome that is always on screen
        // (`Ctrl+Shift+B` hides the sidebar and the dock panel can close), so
        // Settings lives here instead of in a status bar. SSH moved to the
        // workspace header's `+` menu, the workspace list's blank-area menu and
        // the command palette (design/ssh-entry).
        let app_rail_button =
            |id: &'static str, icon: &'static [SvgPathCommand], tooltip_lines: Vec<String>| {
                kit::rail_button(
                    div()
                        .id(id)
                        .w(px(38.0))
                        .h(px(38.0))
                        .rounded(px(self.theme.metrics().radius_md))
                        .flex()
                        .items_center()
                        .justify_center(),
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
                .child(svg_path_icon(icon, self.theme.muted, 18.0))
            };

        let settings_button = app_rail_button(
            "rail-settings",
            RAIL_SETTINGS_ICON,
            vec![
                self.tr("Settings", "设置").to_string(),
                "Ctrl+,".to_string(),
            ],
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.open_settings(cx);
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
                    .children(editor_button)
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
                    .child(settings_button),
            )
            .children(resizer_handle)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_badge_count_uses_the_changed_path_count() {
        let mut status = GitStatus {
            is_repo: true,
            root: PathBuf::from("."),
            branch: "main".to_string(),
            upstream: None,
            ahead: 0,
            behind: 0,
            operation: GitOperation::None,
            files: Vec::new(),
            ignored: vec!["target/".to_string()],
            error: None,
        };
        assert_eq!(git_changed_file_count(None), 0);
        assert_eq!(git_changed_file_count(Some(&status)), 0);

        for path in ["src/main.rs", "src/lib.rs"] {
            status.files.push(GitFile {
                path: path.to_string(),
                orig_path: None,
                index: 'M',
                worktree: 'M',
                staged: true,
                unstaged: true,
                kind: "modified".to_string(),
                label: "M".to_string(),
            });
        }
        assert_eq!(git_changed_file_count(Some(&status)), 2);
    }

    #[test]
    fn larger_counts_keep_a_circular_badge() {
        assert_eq!(git_change_badge_diameter(9), 16.0);
        assert_eq!(git_change_badge_diameter(99), 16.0);
        assert_eq!(git_change_badge_diameter(100), 20.0);
        assert_eq!(git_change_badge_diameter(1000), 24.0);
        assert_eq!(git_change_badge_text_size(9), 10.0);
        assert_eq!(git_change_badge_text_size(100), 9.0);
        assert_eq!(git_change_badge_text_size(1000), 8.0);
    }
}
