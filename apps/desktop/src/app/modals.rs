//! Modal dialogs: file operations, hunks, agents, rename, tabs and workspace.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

impl CobDeckApp {
    pub(super) fn file_dialog_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(dialog) = self.file_dialog.as_ref() else {
            return div().into_any_element();
        };
        let path = dialog.path.clone();
        let error = self.file_error.clone();
        let panel = div()
            .w(px(500.0))
            .rounded_lg()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(self.tr("Delete", "删除")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(theme::text()))
                    .child(path.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(if dialog.remote || !dialog.recyclable {
                        theme::danger()
                    } else {
                        theme::muted()
                    }))
                    .child(if dialog.remote {
                        self.tr("This cannot be undone.", "此操作不可撤销。")
                    } else if dialog.recyclable {
                        self.tr(
                            "It will be moved to the system trash.",
                            "文件会移动到系统回收站。",
                        )
                    } else {
                        self.tr(
                            "The system trash could not be confirmed here. If Windows cannot recycle the file, it will ask before deleting it permanently.",
                            "当前无法确认系统回收站，删除时若必须永久删除，Windows 会再次确认。",
                        )
                    }),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(theme::danger_bg()))
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("file-dialog-cancel")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(theme::input_bg()))
                            .border_1()
                            .border_color(rgba(theme::border_soft()))
                            .text_sm()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.file_dialog = None;
                                this.file_error = None;
                                cx.notify();
                            }))
                            .child(self.tr("Cancel", "取消")),
                    )
                    .child(
                        div()
                            .id("file-dialog-confirm")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(theme::danger_bg()))
                            .border_1()
                            .border_color(rgba(theme::danger_border()))
                            .text_sm()
                            .text_color(rgba(theme::danger()))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.commit_file_dialog(cx);
                            }))
                            .child(self.tr("Delete", "删除")),
                    ),
            );
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(panel)
            .into_any_element()
    }

    pub(super) fn hunk_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = self.hunks.as_ref() else {
            return div().into_any_element();
        };
        let mut rows = Vec::new();
        for (index, hunk) in view.hunks.iter().enumerate() {
            // The modal repaints every frame; the preview lines were split,
            // classified and copied once when the view was created.
            let preview = view.previews.get(index);
            let mut body = preview
                .map(|preview| {
                    preview
                        .lines
                        .iter()
                        .map(|(kind, line)| {
                            let color = match kind {
                                HunkPreviewKind::Added => theme::accent(),
                                HunkPreviewKind::Removed => theme::danger(),
                                HunkPreviewKind::Context => theme::muted(),
                            };
                            div().text_xs().text_color(rgba(color)).child(line.clone())
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if let Some(more) = preview
                .map(|preview| preview.hidden)
                .filter(|&more| more > 0)
            {
                body.push(div().text_xs().text_color(rgba(theme::muted())).child(
                    match self.settings.language {
                        Language::En => format!("… {more} more lines (open the diff for the rest)"),
                        Language::Zh => format!("…还有 {more} 行（完整内容在 diff 里看）"),
                    },
                ));
            }
            let action = if view.staged {
                self.tr("Unstage hunk", "取消暂存此 hunk")
            } else {
                self.tr("Stage hunk", "暂存此 hunk")
            };
            rows.push(
                div()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(theme::border()))
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgba(theme::text()))
                                    .child(hunk.header().to_string()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("apply-hunk-{index}")))
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgba(theme::accent_bg()))
                                    .text_xs()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.apply_hunk(index, cx);
                                    }))
                                    .child(action),
                            ),
                    )
                    .child(div().flex().flex_col().children(body))
                    .into_any_element(),
            );
        }
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(760.0))
                    .max_h(px(720.0))
                    .overflow_hidden()
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(format!("{} · {}", view.path, self.tr("hunks", "hunk"))),
                            )
                            .child(
                                div()
                                    .id("close-hunks")
                                    .px_2()
                                    .text_sm()
                                    .text_color(rgba(theme::muted()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.hunks = None;
                                        cx.notify();
                                    }))
                                    .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .id("hunks-scroll")
                            // A bounded, scrollable list: with many hunks the
                            // dialog used to clip its own content.
                            .max_h(px(520.0))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .overflow_y_scroll()
                            .track_scroll(&self.hunk_scroll)
                            .children(rows),
                    )
                    .when_some(self.git_error.clone(), |this, error| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Stage only some of the file's changes: each block below can be staged or unstaged on its own. Esc closes this.",
                                "这里把文件的改动拆成一块块，可以只暂存/取消暂存其中某一块（部分暂存）。按 Esc 关闭。",
                            )),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn custom_agent_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = self.custom_agent_form.as_ref() else {
            return div().into_any_element();
        };
        let field = |label: &'static str, input: Entity<TextField>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .child(label),
                )
                .child(input)
        };
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(460.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Register custom agent", "注册自定义 Agent")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                            "It is appended to your settings and discovered on the current PATH.",
                            "会追加到设置中，并在当前 PATH 上发现。",
                        )),
                    )
                    .child(field("ID", form.id.clone()))
                    .child(field("NAME", form.name.clone()))
                    .child(field("BIN", form.bin.clone()))
                    .child(field("ARGS", form.args.clone()))
                    .when(form.error.is_some(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .child(form.error.clone().unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("cancel-custom-agent")
                                    .px_3()
                                    .py_1()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgba(theme::border_strong()))
                                    .text_sm()
                                    .text_color(rgba(theme::muted()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.custom_agent_form = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("save-custom-agent")
                                    .px_3()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgba(theme::accent_bg()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.save_custom_agent(cx);
                                    }))
                                    .child(self.tr("Register", "注册")),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Read-only evidence for the active pane's status, mirroring Herdr's
    /// `agent explain`. Kept in a modal so no terminal or editor state changes.
    pub(super) fn explain_agent_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let meta = self
            .active_ids()
            .and_then(|(_, pane)| self.panes.get(&pane))
            .map(|pane| pane.session.meta());

        let mut rows: Vec<(String, String)> = Vec::new();
        if let Some(meta) = &meta {
            let agent = meta
                .agent
                .as_ref()
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| self.tr("none", "无"));
            let source = meta
                .agent_source
                .map(cob_agent::source_label)
                .unwrap_or("—");
            rows.push((self.tr("Agent", "Agent"), format!("{agent} · {source}")));
            rows.push((self.tr("Status", "状态"), self.tr_status(meta.status)));
            rows.push((
                self.tr("Decided by", "判定来源"),
                meta.diagnostics.reason.label().to_string(),
            ));
            rows.push((
                self.tr("Screen manifest", "屏幕清单"),
                if meta.diagnostics.has_manifest {
                    self.tr("yes", "是")
                } else {
                    self.tr("no", "否")
                },
            ));
            rows.push((
                self.tr("Matched rule", "命中规则"),
                meta.diagnostics.screen_rule.unwrap_or("—").to_string(),
            ));
            let mut visible = Vec::new();
            if meta.diagnostics.visible_idle {
                visible.push("idle");
            }
            if meta.diagnostics.visible_blocker {
                visible.push("blocked");
            }
            if meta.diagnostics.visible_working {
                visible.push("working");
            }
            rows.push((
                self.tr("Visible evidence", "可见证据"),
                if visible.is_empty() {
                    "—".to_string()
                } else {
                    visible.join(", ")
                },
            ));
            rows.push((
                self.tr("Integration", "集成上报"),
                meta.diagnostics
                    .integration
                    .map(|state| state.label().to_string())
                    .unwrap_or_else(|| "—".to_string()),
            ));
        } else {
            rows.push((
                self.tr("Session", "会话"),
                self.tr("no active pane", "没有活动窗格"),
            ));
        }

        let title = self.tr("Agent state", "Agent 状态");
        let hint = self.tr(
            "Evidence only; nothing here is persisted.",
            "仅用于诊断，不会持久化。",
        );
        let close = self.tr("Close", "关闭");

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(480.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(title),
                    )
                    .child(div().text_xs().text_color(rgba(theme::muted())).child(hint))
                    .children(rows.into_iter().map(|(label, value)| {
                        div()
                            .flex()
                            .gap_3()
                            .text_sm()
                            .child(
                                div()
                                    .w(px(150.0))
                                    .flex_shrink_0()
                                    .text_color(rgba(theme::muted()))
                                    .child(label),
                            )
                            .child(div().flex_1().child(value))
                    }))
                    .child(
                        div().flex().justify_end().child(
                            div()
                                .id("close-explain-agent")
                                .px_3()
                                .py_1()
                                .rounded_sm()
                                .border_1()
                                .border_color(rgba(theme::border_strong()))
                                .text_sm()
                                .text_color(rgba(theme::muted()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.agent_explain_open = false;
                                    cx.notify();
                                }))
                                .child(close),
                        ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn palette_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        // Keep all results; slide the visible window so the selection is
        // always on screen and later matches remain reachable.
        let total = self.palette_results.len();
        let start = if total <= palette::PALETTE_VISIBLE_ROWS {
            0
        } else {
            let half = palette::PALETTE_VISIBLE_ROWS / 2;
            self.palette_index
                .saturating_sub(half)
                .min(total - palette::PALETTE_VISIBLE_ROWS)
        };
        let mut rows = Vec::new();
        for (offset, item) in self
            .palette_results
            .iter()
            .skip(start)
            .take(palette::PALETTE_VISIBLE_ROWS)
            .enumerate()
        {
            let index = start + offset;
            let active = index == self.palette_index;
            let label = match item {
                PaletteItem::Command { command, .. } => self.tr_command(*command),
                _ => item.label().to_string(),
            };
            let detail = item.detail().to_string();
            let icon = match item {
                PaletteItem::Command { .. } => "›",
                PaletteItem::File { .. } => "·",
                PaletteItem::Content { .. } => "↦",
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("palette-{index}")))
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .when(active, |this| this.bg(rgba(theme::selected())))
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.palette_execute(index, window, cx);
                    }))
                    .child(
                        div()
                            .w(px(14.0))
                            .text_xs()
                            .text_color(rgba(if active {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child(icon),
                    )
                    .child(
                        div()
                            .max_w(px(280.0))
                            .overflow_hidden()
                            .text_sm()
                            .text_color(rgba(theme::text()))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_xs()
                            .text_color(rgba(theme::faint()))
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
                    .text_color(rgba(theme::muted()))
                    .child(if self.palette_busy {
                        "searching…"
                    } else {
                        "no results"
                    })
                    .into_any_element(),
            );
        }

        let mut panel = div()
            .w(px(680.0))
            .max_h(px(520.0))
            .mt(px(80.0))
            .rounded_lg()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .flex()
            .flex_col()
            .overflow_hidden()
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
                    .text_color(rgba(theme::danger()))
                    .child(error.clone()),
            );
        }
        panel = panel.child(
            div()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(rgba(theme::border()))
                .text_xs()
                .text_color(rgba(theme::dim()))
                .child(self.tr(
                    "↑↓ select · Enter open · Esc close · ? content search",
                    "↑↓ 选择 · Enter 打开 · Esc 关闭 · ? 搜索内容",
                )),
        );

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_start()
            .justify_center()
            .bg(theme::overlay())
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
            .child(panel.on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, _window, cx| {
                    cx.stop_propagation();
                }),
            ))
            .into_any_element()
    }

    pub(super) fn rename_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.rename.as_ref() else {
            return div().into_any_element();
        };
        let input = state.input.clone();
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(360.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Rename", "重命名")),
                    )
                    .child(field_label_string(self.tr("NAME", "名称")))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("rename-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.rename = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("rename-save")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.commit_rename(cx);
                                    }))
                                    .child(self.tr("Save", "保存")),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn new_tab_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.new_tab_input.clone() else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(440.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("New tab", "新建标签")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Name this tab. Press Enter to create it.",
                                "给标签起个名字，按 Enter 创建。",
                            )),
                    )
                    .child(field_label_string(self.tr("TAB NAME", "标签名称")))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("new-tab-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.new_tab_input = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("new-tab-create")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::accent_hover())))
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.commit_new_tab(window, cx);
                                    }))
                                    .child(self.tr("Create", "创建")),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn workspace_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.workspace_input.clone() else {
            return div().into_any_element();
        };
        let error = self.workspace_error.clone();
        let remote = self.is_remote();
        let recent_section = if remote {
            self.remote_workspace_recent_section(cx)
        } else {
            self.workspace_recent_section(cx)
        };
        let picker_section = remote
            .then(|| self.remote_picker_section(cx))
            .unwrap_or_else(|| div().into_any_element());
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(560.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(if remote {
                                self.tr("Open Remote Folder", "打开远程文件夹")
                            } else {
                                self.tr("Add workspace", "添加工作区")
                            }),
                    )
                    .child(div().text_xs().text_color(rgba(theme::muted())).child(if remote {
                        self.tr(
                            "Type a folder on the SSH host. Subfolders appear as you type; click one to enter it.",
                            "输入 SSH 主机上的目录。输入时会列出子目录，点击即可进入。",
                        )
                    } else {
                        self.tr(
                            "A workspace is a local folder. Recent local folders and SSH sessions are listed below.",
                            "工作区是本地目录。下面可以快速选择最近打开的本机目录或 SSH 会话。",
                        )
                    }))
                    .child(field_label_string(if remote {
                        self.tr("REMOTE FOLDER", "远程目录")
                    } else {
                        self.tr("FOLDER", "目录")
                    }))
                    .child(input)
                    .child(picker_section)
                    .child(recent_section)
                    .when(error.is_some(), |this| {
                        this.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(rgba(theme::danger_bg()))
                                .text_xs()
                                .text_color(rgba(theme::danger_text()))
                                .child(error.clone().unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("workspace-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.workspace_input = None;
                                        this.workspace_error = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("workspace-add")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::accent_hover())))
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.commit_workspace(window, cx);
                                    }))
                                    .child(if remote {
                                        self.tr("Open", "打开")
                                    } else {
                                        self.tr("Add", "添加")
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Shared overlay + card + Cancel/Confirm scaffold for the small
    /// confirmation dialogs. `content` is the title/body column; the helper
    /// owns the shell, spacing and action buttons so every dialog looks and
    /// behaves the same.
    pub(super) fn confirm_dialog<OnCancel, OnConfirm>(
        &self,
        cx: &mut Context<Self>,
        width: f32,
        content: Vec<AnyElement>,
        cancel_id: &'static str,
        cancel_label: impl IntoElement,
        on_cancel: OnCancel,
        confirm_id: &'static str,
        confirm_label: impl IntoElement,
        danger: bool,
        on_confirm: OnConfirm,
    ) -> AnyElement
    where
        OnCancel: Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        OnConfirm: Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    {
        let cancel = div()
            .id(cancel_id)
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgba(theme::input_bg()))
            .border_1()
            .border_color(rgba(theme::border_soft()))
            .text_sm()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover_strong())))
            .on_click(
                cx.listener(move |this, event, window, cx| on_cancel(this, event, window, cx)),
            )
            .child(cancel_label);

        let confirm = if danger {
            div()
                .id(confirm_id)
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgba(theme::danger_bg()))
                .border_1()
                .border_color(rgba(theme::danger_border()))
                .text_sm()
                .text_color(rgba(theme::danger_text()))
                .cursor_pointer()
                .hover(|style| {
                    style
                        .bg(rgba(theme::danger()))
                        .text_color(rgba(theme::bg()))
                })
                .on_click(
                    cx.listener(move |this, event, window, cx| on_confirm(this, event, window, cx)),
                )
                .child(confirm_label)
        } else {
            div()
                .id(confirm_id)
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgba(theme::accent_bg()))
                .border_1()
                .border_color(rgba(theme::accent_border()))
                .text_sm()
                .text_color(rgba(theme::accent()))
                .cursor_pointer()
                .hover(|style| style.bg(rgba(theme::hover_strong())))
                .on_click(
                    cx.listener(move |this, event, window, cx| on_confirm(this, event, window, cx)),
                )
                .child(confirm_label)
        };

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(width))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(content)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(cancel)
                            .child(confirm),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn close_workspace_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.pending_workspace_close.clone() else {
            return div().into_any_element();
        };
        let name = self
            .workspaces
            .get(&id)
            .map(|workspace| workspace.name.clone())
            .unwrap_or_else(|| self.tr("this workspace", "此工作区").to_string());
        self.confirm_dialog(
            cx,
            460.0,
            vec![
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(self.tr("Close workspace", "关闭工作区"))
                    .into_any_element(),
                div()
                    .text_sm()
                    .text_color(rgba(theme::text_secondary()))
                    .child(match self.settings.language {
                        Language::En => format!("Close \"{name}\"?"),
                        Language::Zh => format!("要关闭“{name}”吗？"),
                    })
                    .into_any_element(),
                div()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(self.tr(
                        "Its tabs and terminal sessions will end. The folder itself is not deleted.",
                        "该工作区里的标签页和终端会话会结束，文件夹本身不会被删除。",
                    ))
                    .into_any_element(),
            ],
            "close-workspace-cancel",
            self.tr("Cancel", "取消"),
            |this, _event, _window, cx| {
                this.pending_workspace_close = None;
                cx.notify();
            },
            "close-workspace-confirm",
            self.tr("Close", "关闭"),
            true,
            |this, _event, window, cx| this.confirm_remove_workspace(window, cx),
        )
    }

    /// Confirmation shown when the window's close button is pressed.
    pub(super) fn app_close_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        self.confirm_dialog(
            cx,
            420.0,
            vec![
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(self.tr("Quit?", "退出？"))
                    .into_any_element(),
                div()
                    .text_sm()
                    .text_color(rgba(theme::text_secondary()))
                    .child(self.tr(
                        "All terminal sessions in this window will end.",
                        "此窗口的所有终端会话都会结束。",
                    ))
                    .into_any_element(),
            ],
            "app-close-cancel",
            self.tr("Cancel", "取消"),
            |this, _event, _window, cx| {
                this.pending_app_close = false;
                cx.notify();
            },
            "app-close-confirm",
            self.tr("Quit", "退出"),
            true,
            |_this, _event, window, _cx| window.remove_window(),
        )
    }
}
