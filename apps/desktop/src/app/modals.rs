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
            .rounded(px(self.theme.metrics().radius_md))
            .bg(rgba(self.theme.panel))
            .border_1()
            .border_color(rgba(self.theme.border_strong))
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
                    .text_color(rgba(self.theme.text))
                    .child(path.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(if dialog.remote || !dialog.recyclable {
                        self.theme.danger
                    } else {
                        self.theme.muted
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
                        .rounded(px(self.theme.metrics().radius_sm))
                        .bg(rgba(self.theme.danger_bg))
                        .text_xs()
                        .text_color(rgba(self.theme.danger_text))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        kit::button(
                            div().id("file-dialog-cancel"),
                            &self.theme,
                            kit::ButtonKind::Secondary,
                            kit::ButtonSize::Dialog,
                        )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.file_dialog = None;
                                this.file_error = None;
                                cx.notify();
                            }))
                            .child(self.tr("Cancel", "取消")),
                    )
                    .child(
                        kit::button(
                            div().id("file-dialog-confirm"),
                            &self.theme,
                            kit::ButtonKind::Danger,
                            kit::ButtonSize::Dialog,
                        )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.commit_file_dialog(cx);
                            }))
                            .child(self.tr("Delete", "删除")),
                    ),
            );
        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(panel, self.enter_animation()))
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
                                HunkPreviewKind::Added => self.theme.accent,
                                HunkPreviewKind::Removed => self.theme.danger,
                                HunkPreviewKind::Context => self.theme.muted,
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
                body.push(div().text_xs().text_color(rgba(self.theme.muted)).child(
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
            let selected = index == self.hunk_selection;
            rows.push(
                div()
                    .rounded(px(self.theme.metrics().radius_sm))
                    .border_1()
                    .border_color(rgba(if selected {
                        self.theme.accent_border
                    } else {
                        self.theme.border
                    }))
                    .when(selected, |this| this.bg(rgba(self.theme.accent_bg)))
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
                                    .text_color(rgba(self.theme.text))
                                    .child(hunk.header().to_string()),
                            )
                            .child(
                                kit::button(
                                    div().id(SharedString::from(format!("apply-hunk-{index}"))),
                                    &self.theme,
                                    kit::ButtonKind::Accent,
                                    kit::ButtonSize::Compact,
                                )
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
        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(760.0))
                    .max_h(px(720.0))
                    .overflow_hidden()
                    .rounded(px(self.theme.metrics().radius_md))
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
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
                                kit::icon_button(
                                    div().id("close-hunks").px_2().text_sm(),
                                    &self.theme,
                                )
                                    .text_color(rgba(self.theme.muted))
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
                                .text_color(rgba(self.theme.danger))
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(self.tr(
                                "Stage only some of the file's changes: each block below can be staged or unstaged on its own. Esc closes this.",
                                "这里把文件的改动拆成一块块，可以只暂存/取消暂存其中某一块（部分暂存）。按 Esc 关闭。",
                            )),
                    )
            , self.enter_animation()))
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
                        .text_color(rgba(self.theme.muted))
                        .child(label),
                )
                .child(input)
        };
        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(460.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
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
                            .text_color(rgba(self.theme.muted))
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
                                .text_color(rgba(self.theme.danger))
                                .child(form.error.clone().unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                kit::button(
                                    div().id("cancel-custom-agent"),
                                    &self.theme,
                                    kit::ButtonKind::Secondary,
                                    kit::ButtonSize::Compact,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.custom_agent_form = None;
                                    cx.notify();
                                }))
                                .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                kit::button(
                                    div().id("save-custom-agent"),
                                    &self.theme,
                                    kit::ButtonKind::Accent,
                                    kit::ButtonSize::Compact,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.save_custom_agent(cx);
                                }))
                                .child(self.tr("Register", "注册")),
                            ),
                    ),
                self.enter_animation(),
            ))
            .into_any_element()
    }

    /// Read-only evidence for the active pane's status, mirroring Herdr's
    /// `agent explain`. Kept in a modal so no terminal or editor state changes.
    pub(super) fn explain_agent_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let meta = self
            .active_ids()
            .and_then(|(_, pane)| self.panes.get(&pane))
            .map(|pane| pane.session.meta());

        let mut rows: Vec<(&'static str, String)> = Vec::new();
        if let Some(meta) = &meta {
            let agent = meta
                .agent
                .as_ref()
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| self.tr("none", "无").to_string());
            let source = meta
                .agent_source
                .map(cob_agent::source_label)
                .unwrap_or("—");
            rows.push((self.tr("Agent", "Agent"), format!("{agent} · {source}")));
            rows.push((
                self.tr("Client version", "客户端版本"),
                meta.agent
                    .as_ref()
                    .and_then(|agent| agent.version.clone())
                    .unwrap_or_else(|| "unknown".to_string()),
            ));
            rows.push((
                self.tr("Status", "状态"),
                self.tr_status(meta.status).to_string(),
            ));
            rows.push((
                self.tr("Decided by", "判定来源"),
                meta.diagnostics.reason.label().to_string(),
            ));
            rows.push((
                self.tr("Screen manifest", "屏幕清单"),
                (if meta.diagnostics.has_manifest {
                    self.tr("yes", "是")
                } else {
                    self.tr("no", "否")
                })
                .to_string(),
            ));
            if let Some(manifest) = &meta.diagnostics.manifest {
                let source = match &manifest.source {
                    cob_agent::ManifestSource::Builtin => "builtin".to_string(),
                    cob_agent::ManifestSource::Override(path) => {
                        path.to_string_lossy().into_owned()
                    }
                };
                rows.push((
                    self.tr("Manifest version", "清单版本"),
                    format!("{} · v{}", manifest.source.label(), manifest.version),
                ));
                rows.push((self.tr("Manifest id", "清单 ID"), manifest.id.clone()));
                rows.push((
                    self.tr("Manifest match", "清单匹配"),
                    manifest.match_kind.label().to_string(),
                ));
                rows.push((self.tr("Manifest source", "清单来源"), source));
                if let Some(warning) = &manifest.warning {
                    rows.push((self.tr("Manifest warning", "清单警告"), warning.clone()));
                }
            }
            if let Some(issue) = &meta.diagnostics.manifest_issue {
                rows.push((self.tr("Manifest issue", "清单适配问题"), issue.clone()));
            }
            rows.push((
                self.tr("Matched rule", "命中规则"),
                meta.diagnostics
                    .screen_rule
                    .as_deref()
                    .unwrap_or("—")
                    .to_string(),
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
                self.tr("no active pane", "没有活动窗格").to_string(),
            ));
        }

        let title = self.tr("Agent state", "Agent 状态");
        let hint = self.tr(
            "Evidence only; nothing here is persisted.",
            "仅用于诊断，不会持久化。",
        );
        let close = self.tr("Close", "关闭");

        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(480.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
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
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(hint),
                    )
                    .children(rows.into_iter().map(|(label, value)| {
                        div()
                            .flex()
                            .gap_3()
                            .text_sm()
                            .child(
                                div()
                                    .w(px(150.0))
                                    .flex_shrink_0()
                                    .text_color(rgba(self.theme.muted))
                                    .child(label),
                            )
                            .child(div().flex_1().child(value))
                    }))
                    .child(
                        div().flex().justify_end().child(
                            kit::button(
                                div().id("close-explain-agent"),
                                &self.theme,
                                kit::ButtonKind::Secondary,
                                kit::ButtonSize::Compact,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.agent_explain_open = false;
                                cx.notify();
                            }))
                            .child(close),
                        ),
                    ),
                self.enter_animation(),
            ))
            .into_any_element()
    }

    pub(super) fn rename_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.rename.as_ref() else {
            return div().into_any_element();
        };
        let input = state.input.clone();
        let workspace_tag = matches!(&state.target, RenameTarget::WorkspaceTag { .. });
        let title = if workspace_tag {
            self.tr("Workspace tag", "工作区标签")
        } else {
            self.tr("Rename", "重命名")
        };
        let field = if workspace_tag {
            self.tr("TAG", "标签")
        } else {
            self.tr("NAME", "名称")
        };
        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(360.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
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
                    .child(field_label_string(&self.theme, field))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                kit::button(
                                    div().id("rename-cancel"),
                                    &self.theme,
                                    kit::ButtonKind::Secondary,
                                    kit::ButtonSize::Dialog,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.rename = None;
                                    cx.notify();
                                }))
                                .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                kit::button(
                                    div().id("rename-save"),
                                    &self.theme,
                                    kit::ButtonKind::Primary,
                                    kit::ButtonSize::Dialog,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.commit_rename(cx);
                                }))
                                .child(self.tr("Save", "保存")),
                            ),
                    ),
                self.enter_animation(),
            ))
            .into_any_element()
    }

    pub(super) fn new_tab_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.new_tab_input.clone() else {
            return div().into_any_element();
        };
        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(440.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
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
                            .text_color(rgba(self.theme.muted))
                            .child(self.tr(
                                "Name this tab. Press Enter to create it.",
                                "给标签起个名字，按 Enter 创建。",
                            )),
                    )
                    .child(field_label_string(
                        &self.theme,
                        self.tr("TAB NAME", "标签名称"),
                    ))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                kit::button(
                                    div().id("new-tab-cancel"),
                                    &self.theme,
                                    kit::ButtonKind::Secondary,
                                    kit::ButtonSize::Dialog,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.new_tab_input = None;
                                    cx.notify();
                                }))
                                .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                kit::button(
                                    div().id("new-tab-create"),
                                    &self.theme,
                                    kit::ButtonKind::Primary,
                                    kit::ButtonSize::Dialog,
                                )
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.commit_new_tab(window, cx);
                                }))
                                .child(self.tr("Create", "创建")),
                            ),
                    ),
                self.enter_animation(),
            ))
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
        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(560.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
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
                    .child(div().text_xs().text_color(rgba(self.theme.muted)).child(if remote {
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
                    .child(field_label_string(&self.theme, if remote {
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
                                .rounded(px(self.theme.metrics().radius_sm))
                                .bg(rgba(self.theme.danger_bg))
                                .text_xs()
                                .text_color(rgba(self.theme.danger_text))
                                .child(error.clone().unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                kit::button(
                                    div().id("workspace-cancel"),
                                    &self.theme,
                                    kit::ButtonKind::Secondary,
                                    kit::ButtonSize::Dialog,
                                )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.workspace_input = None;
                                        this.workspace_error = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                kit::button(
                                    div().id("workspace-add"),
                                    &self.theme,
                                    kit::ButtonKind::Primary,
                                    kit::ButtonSize::Dialog,
                                )
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.commit_workspace(window, cx);
                                    }))
                                    .child(if remote {
                                        self.tr("Open", "打开")
                                    } else {
                                        self.tr("Add", "添加")
                                    }),
                            ),
                    )
            , self.enter_animation()))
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
        let cancel = kit::button(
            div().id(cancel_id),
            &self.theme,
            kit::ButtonKind::Secondary,
            kit::ButtonSize::Dialog,
        )
        .on_click(cx.listener(move |this, event, window, cx| on_cancel(this, event, window, cx)))
        .child(cancel_label);

        let confirm = if danger {
            kit::button(
                div().id(confirm_id),
                &self.theme,
                kit::ButtonKind::Danger,
                kit::ButtonSize::Dialog,
            )
            .on_click(
                cx.listener(move |this, event, window, cx| on_confirm(this, event, window, cx)),
            )
            .child(confirm_label)
        } else {
            kit::button(
                div().id(confirm_id),
                &self.theme,
                kit::ButtonKind::Primary,
                kit::ButtonSize::Dialog,
            )
            .on_click(
                cx.listener(move |this, event, window, cx| on_confirm(this, event, window, cx)),
            )
            .child(confirm_label)
        };

        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                kit::card(&self.theme, Some(width)).children(content).child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(cancel)
                        .child(confirm),
                ),
                self.enter_animation(),
            ))
            .into_any_element()
    }

    pub(super) fn close_workspace_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_workspace_close.clone() else {
            return div().into_any_element();
        };
        let name = self
            .workspaces
            .get(&pending.id)
            .map(|workspace| workspace.name.clone())
            .or_else(|| {
                pending.host.as_deref().and_then(|host| {
                    self.hosts
                        .get(host)
                        .and_then(|slot| slot.state.workspaces.get(&pending.id))
                        .map(|workspace| workspace.name.clone())
                })
            })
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
                    .text_color(rgba(self.theme.text_secondary))
                    .child(match self.settings.language {
                        Language::En => format!("Close \"{name}\"?"),
                        Language::Zh => format!("要关闭“{name}”吗？"),
                    })
                    .into_any_element(),
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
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

    /// Confirmation for one of the host menu's destructive actions. The copy
    /// and the button follow the design: disconnect keeps the workspaces,
    /// close-all removes them from the sidebar, pop-out moves the live host to
    /// another window without reconnecting.
    pub(super) fn host_action_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(action) = self.pending_host_action.as_ref() else {
            return div().into_any_element();
        };
        let (host_id, kind) = match action {
            PendingHostAction::Disconnect(host) => (host.clone(), 0),
            PendingHostAction::CloseAll(host) => (host.clone(), 1),
            PendingHostAction::PopOut(host) => (host.clone(), 2),
        };
        let Some((identity, workspaces, sessions)) = self.host_stats(&host_id) else {
            return div().into_any_element();
        };
        let address = identity.address();
        let zh = matches!(self.settings.language, Language::Zh);
        let title = match kind {
            0 if zh => format!("断开 {address}？"),
            0 => format!("Disconnect {address}?"),
            1 if zh => format!("关闭 {address} 的全部 {workspaces} 个工作区？"),
            1 => format!("Close all {workspaces} workspaces on {address}?"),
            _ if zh => format!("把 {address} 移到新窗口？"),
            _ => format!("Move {address} to a new window?"),
        };
        let body = match kind {
            0 if zh => {
                "这台主机上的全部会话会被结束（包括正在运行的 Agent）。工作区会保留在侧栏，点主机行可以重新连接。".to_string()
            }
            0 => "All sessions on this host will end (including running agents). Its workspaces stay in the sidebar; click the host row to reconnect.".to_string(),
            1 if zh => {
                "这些工作区里的会话会被结束，工作区从侧栏移除；远端目录不会被删除。".to_string()
            }
            1 => "Sessions in these workspaces will end and the workspaces are removed from the sidebar; the remote directories are not deleted.".to_string(),
            _ if zh => format!(
                "它的 {workspaces} 个工作区、{sessions} 个会话会整体移到新窗口，会话不会中断（不重连）；当前窗口不再显示这台主机。"
            ),
            _ => format!(
                "Its {workspaces} workspaces and {sessions} sessions move to the new window without reconnecting. The current window no longer shows this host."
            ),
        };
        let confirm_cancel = match kind {
            0 if zh => "断开连接",
            0 => "Disconnect",
            1 if zh => "关闭全部",
            1 => "Close all",
            _ if zh => "移到新窗口",
            _ => "Move to new window",
        };
        self.confirm_dialog(
            cx,
            480.0,
            vec![
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(title)
                    .into_any_element(),
                div()
                    .text_sm()
                    .text_color(rgba(self.theme.text_secondary))
                    .child(body)
                    .into_any_element(),
            ],
            "host-action-cancel",
            self.tr("Cancel", "取消"),
            |this, _event, _window, cx| this.cancel_host_action(cx),
            "host-action-confirm",
            confirm_cancel,
            true,
            |this, _event, window, cx| this.confirm_host_action(window, cx),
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
                    .text_color(rgba(self.theme.text_secondary))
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
