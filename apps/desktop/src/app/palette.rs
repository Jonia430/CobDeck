//! Command palette: query model and the palette modal.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`.

use super::*;

use cob_search::plan::SearchMode;

use crate::fs_service::SearchRequest;

/// The palette paints a fixed window of rows and scrolls that window to keep
/// the selection visible. All results stay in memory, so Enter can never run a
/// hidden entry and the 13th+ match is reachable with the arrow keys.
pub(super) const PALETTE_VISIBLE_ROWS: usize = 12;

/// File and content results reserve two lines for the path. Eight of those
/// rows occupy the same height as the twelve single-line command rows above,
/// so neither kind of result is clipped by the palette's maximum height.
const PALETTE_RESULT_VISIBLE_ROWS: usize = 8;
const PALETTE_ROW_HEIGHT: f32 = 32.0;
const PALETTE_PATH_ROW_HEIGHT: f32 = 48.0;
const PALETTE_FILE_DETAIL_WIDTH: f32 = 40.0;
const PALETTE_CONTENT_DETAIL_WIDTH: f32 = 180.0;

fn palette_row_height(item: &PaletteItem) -> f32 {
    match item {
        PaletteItem::Command { .. } => PALETTE_ROW_HEIGHT,
        PaletteItem::File { .. } | PaletteItem::Content { .. } => PALETTE_PATH_ROW_HEIGHT,
    }
}

fn palette_visible_rows(query: &str) -> usize {
    if query.is_empty() {
        PALETTE_VISIBLE_ROWS
    } else {
        PALETTE_RESULT_VISIBLE_ROWS
    }
}

impl CobDeckApp {
    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_results = palette_commands("");
        self.palette_index = 0;
        self.palette_error = None;
        self.palette_busy = false;
        self.palette_generation += 1;
        self.palette_input.update(cx, |field, cx| field.clear(cx));
        let input = self.palette_input.clone();
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.palette_busy = false;
        self.palette_generation += 1;
        self.palette_debounce = self.palette_debounce.wrapping_add(1);
        self.cancel_palette_search();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Stop the palette's content walk, if one is running. A superseded query
    /// must not keep scanning the tree while the next one is already queued.
    fn cancel_palette_search(&mut self) {
        if let Some(cancel) = self.palette_cancel.take() {
            cancel.cancel();
        }
    }

    pub(super) fn sync_palette(&mut self, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let query = self.palette_input.read(cx).value().trim().to_string();
        if query == self.palette_query {
            return;
        }
        self.palette_query = query.clone();
        self.palette_index = 0;
        self.palette_error = None;
        // Any query change supersedes both the running content walk and a
        // pending debounce timer.
        self.cancel_palette_search();
        self.palette_debounce = self.palette_debounce.wrapping_add(1);
        let commands = palette_commands(&query);
        if let Some(term) = query.strip_prefix('?') {
            let term = term.trim().to_string();
            self.palette_results = commands;
            self.palette_busy = false;
            if term.chars().count() < 2 {
                return;
            }
            let options = SearchOptions {
                hidden: self.tree.explorer.show_hidden(),
                exclude: self.settings.search.exclude.clone(),
                use_gitignore: false,
                ..SearchOptions::default()
            };
            self.palette_generation += 1;
            let generation = self.palette_generation;
            // One walk per pause: typing "?hello" must not start five full-tree
            // traversals that all compete with the UI.
            self.palette_debounce = self.palette_debounce.wrapping_add(1);
            let debounce = self.palette_debounce;
            self.palette_busy = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.palette_debounce == debounce {
                        this.start_palette_content_search(term, options, generation, cx);
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        }

        self.palette_results = commands;
        self.palette_busy = false;
        if !query.is_empty()
            && let Some(service) = self.files_service()
        {
            self.palette_generation += 1;
            let generation = self.palette_generation;
            self.palette_busy = true;
            let rx = service.find_names(
                query.clone(),
                30,
                Duration::from_secs(5),
                self.settings.search.exclude.clone(),
            );
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.palette_generation != generation {
                        return;
                    }
                    this.palette_busy = false;
                    match result {
                        Ok(hits) => this.palette_results.extend(hits.into_iter().map(|hit| {
                            PaletteItem::File {
                                path: hit.path,
                                line: None,
                            }
                        })),
                        Err(error) => this.palette_error = Some(error),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Start the debounced `?term` content walk. The debounce timer calls this
    /// only while its token is still current, so a query typed during the
    /// pause never starts a walk.
    fn start_palette_content_search(
        &mut self,
        term: String,
        options: SearchOptions,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.files_service() else {
            self.palette_busy = false;
            self.palette_error = Some(self.tr("no workspace", "没有工作区").to_string());
            cx.notify();
            return;
        };
        self.cancel_palette_search();
        let cancel = cob_fs::Cancellation::new();
        self.palette_cancel = Some(cancel.clone());
        let rx = service.search(SearchRequest {
            query: term,
            options,
            mode: SearchMode::Content { limit: 100 },
            name_limit: 0,
            name_timeout: Duration::ZERO,
            excludes: Vec::new(),
            timeout: Duration::from_secs(8),
            cancel,
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.palette_generation != generation {
                    return;
                }
                this.palette_busy = false;
                match result {
                    Ok(result) => {
                        this.palette_results
                            .extend(result.hits.into_iter().map(|hit| PaletteItem::Content {
                                path: hit.path,
                                line: hit.line,
                                column: hit.column,
                                preview: hit.preview.chars().take(160).collect(),
                            }));
                        if result.timed_out {
                            this.palette_error = Some(
                                this.tr(
                                    "search timed out; refine the query",
                                    "搜索超时，请缩小查询范围",
                                )
                                .to_string(),
                            );
                        }
                    }
                    Err(error) => this.palette_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn palette_execute(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.palette_results.get(index).cloned() else {
            return;
        };
        self.close_palette(window, cx);
        match item {
            PaletteItem::Command { command, .. } => match command {
                PaletteCommand::NewLocalWindow => {
                    if let Err(error) = self.open_local_window(cx) {
                        self.error = Some(error);
                    }
                }
                PaletteCommand::NewWorkspace => {
                    // Same dialog as the sidebar's `+` menu: local windows list
                    // recent folders, remote windows pick a remote directory.
                    self.open_workspace_modal(window, cx);
                }
                PaletteCommand::NewShell => {
                    self.spawn_local_tab(window, cx);
                }
                PaletteCommand::SplitRight => {
                    self.split_active(SplitDirection::Row, window, cx);
                }
                PaletteCommand::SplitDown => {
                    self.split_active(SplitDirection::Column, window, cx);
                }
                PaletteCommand::ToggleFiles => {
                    self.toggle_dock_tab(DockTab::Files, cx);
                }
                PaletteCommand::Git => {
                    self.show_dock_tab(DockTab::Git, cx);
                }
                PaletteCommand::ConnectSsh => {
                    self.open_ssh_picker(cx);
                }
                PaletteCommand::RefreshAgents => {
                    self.scan_agents(cx);
                }
                PaletteCommand::ExplainAgent => {
                    self.agent_explain_open = true;
                }
                PaletteCommand::Settings => {
                    self.open_settings(window, cx);
                }
            },
            PaletteItem::File { path, line } => {
                self.open_at(&path, line, window, cx);
            }
            PaletteItem::Content { path, line, .. } => {
                self.open_at(&path, Some(line), window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn palette_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        // Keep all results; slide the visible window so the selection is
        // always on screen and later matches remain reachable.
        let total = self.palette_results.len();
        let visible_rows = palette_visible_rows(&self.palette_query);
        let start = if total <= visible_rows {
            0
        } else {
            let half = visible_rows / 2;
            self.palette_index
                .saturating_sub(half)
                .min(total - visible_rows)
        };
        let mut rows = Vec::new();
        for (offset, item) in self
            .palette_results
            .iter()
            .skip(start)
            .take(visible_rows)
            .enumerate()
        {
            let index = start + offset;
            let active = index == self.palette_index;
            let is_path_result =
                matches!(item, PaletteItem::File { .. } | PaletteItem::Content { .. });
            let label = match item {
                PaletteItem::Command { command, .. } => self.tr_command(*command).to_string(),
                _ => item.label().to_string(),
            };
            let detail = item.detail().to_string();
            let icon = match item {
                PaletteItem::Command { .. } => "›",
                PaletteItem::File { .. } => "·",
                PaletteItem::Content { .. } => "↦",
            };
            rows.push(
                kit::row(
                    div().id(SharedString::from(format!("palette-{index}"))),
                    &self.theme,
                    kit::RowProps {
                        height: palette_row_height(item),
                        padding_left: 12.0,
                        ..kit::RowProps::list().selected(active)
                    },
                )
                .gap_2()
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.palette_execute(index, window, cx);
                }))
                .child(
                    div()
                        .w(px(14.0))
                        .text_xs()
                        .text_color(rgba(if active {
                            self.theme.accent
                        } else {
                            self.theme.muted
                        }))
                        .child(icon),
                )
                .child(if is_path_result {
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_sm()
                        .text_color(rgba(self.theme.text))
                        .child(label)
                } else {
                    div()
                        .max_w(px(280.0))
                        .whitespace_nowrap()
                        .line_clamp(1)
                        .text_ellipsis()
                        .text_sm()
                        .text_color(rgba(self.theme.text))
                        .child(label)
                })
                .child(
                    div()
                        .when(is_path_result, |this| {
                            let width = match item {
                                PaletteItem::Content { .. } => PALETTE_CONTENT_DETAIL_WIDTH,
                                _ => PALETTE_FILE_DETAIL_WIDTH,
                            };
                            this.w(px(width)).flex_shrink_0()
                        })
                        .when(!is_path_result, |this| this.flex_1())
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .line_clamp(if is_path_result { 2 } else { 1 })
                        .text_ellipsis()
                        .text_xs()
                        .text_color(rgba(self.theme.faint))
                        .child(detail),
                )
                .into_any_element(),
            );
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(if self.palette_busy {
                        "searching…"
                    } else {
                        "no results"
                    })
                    .into_any_element(),
            );
        }

        let mut panel = kit::palette(&self.theme)
            .w(px(680.0))
            .max_h(px(520.0))
            .mt(px(80.0))
            .child(div().p_3().child(self.palette_input.clone()))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .children(rows),
            );
        if let Some(error) = &self.palette_error {
            panel = panel.child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(rgba(self.theme.danger))
                    .child(error.clone()),
            );
        }
        panel = panel.child(
            div()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(rgba(self.theme.border))
                .text_xs()
                .text_color(rgba(self.theme.dim))
                .child(self.tr(
                    "↑↓ select · Enter open · Esc close · ? content search",
                    "↑↓ 选择 · Enter 打开 · Esc 关闭 · ? 搜索内容",
                )),
        );

        let panel = panel.on_mouse_down(
            MouseButton::Left,
            cx.listener(|_this, _event, _window, cx| {
                cx.stop_propagation();
            }),
        );
        // A short rise-and-fade as the palette mounts. Motion is off when the
        // theme, the OS or the frame gate says so, and the settled look is
        // identical either way.
        let panel =
            crate::ui::motion::rise_in(panel, "command-palette-enter", self.enter_animation());

        kit::top_center(kit::backdrop(&self.theme, true, self.enter_animation()))
            // Clicking the backdrop dismisses the palette, like VS Code.
            // Clicks inside the panel are stopped there so the panel itself
            // stays open (a click on a row still runs that row's action).
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    cx.stop_propagation();
                    this.close_palette(window, cx);
                }),
            )
            .child(panel)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_results_reserve_two_lines_and_keep_the_palette_height() {
        let command = PaletteItem::Command {
            command: PaletteCommand::Settings,
            label: "Settings".to_string(),
            detail: "language, agents, shortcuts".to_string(),
        };
        let file = PaletteItem::File {
            path: "design/glide/glass.html".to_string(),
            line: None,
        };
        let content = PaletteItem::Content {
            path: "vendor/libghostty-vt/1.0.1/source.c".to_string(),
            line: 1,
            column: 1,
            preview: "match".to_string(),
        };

        assert_eq!(palette_row_height(&command), PALETTE_ROW_HEIGHT);
        assert_eq!(palette_row_height(&file), PALETTE_PATH_ROW_HEIGHT);
        assert_eq!(palette_row_height(&content), PALETTE_PATH_ROW_HEIGHT);
        assert_eq!(
            PALETTE_VISIBLE_ROWS as f32 * PALETTE_ROW_HEIGHT,
            PALETTE_RESULT_VISIBLE_ROWS as f32 * PALETTE_PATH_ROW_HEIGHT
        );
        assert_eq!(palette_visible_rows(""), PALETTE_VISIBLE_ROWS);
        assert_eq!(palette_visible_rows("ssh"), PALETTE_RESULT_VISIBLE_ROWS);
    }
}
