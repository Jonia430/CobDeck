//! Settings: persistence, theme and prompt, toggles, and the settings modal.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

impl CobDeckApp {
    pub(super) fn apply_font_size(&mut self, cx: &mut Context<Self>) {
        let size = self.settings.font_size;
        for pane in self.panes.values() {
            pane.view.update(cx, |view, cx| {
                view.font_size = size;
                cx.notify();
            });
        }
        for space in self.spaces.values() {
            for pane in space.panes.values() {
                pane.view.update(cx, |view, cx| {
                    view.font_size = size;
                    cx.notify();
                });
            }
        }
    }

    /// `editor.autoSave = onWindowChange`: save dirty buffers when the window
    /// loses activation.
    pub(super) fn handle_window_autosave(&mut self, window: &Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        if self.last_window_active
            && !active
            && matches!(self.settings.editor.auto_save, AutoSaveMode::OnWindowChange)
        {
            self.autosave_dirty_files(cx);
        }
        // Returning to the window is the fallback refresh for sources without
        // a watcher (SFTP) and for dropped local notifications.
        if !self.last_window_active && active {
            self.reload_tree();
            if self.active_remote().is_some() {
                self.reload_remote_tree(cx);
                self.refresh_remote_git(cx);
            } else if self.settings.scm.auto_refresh {
                self.refresh_git_async(cx);
            }
        }
        self.last_window_active = active;
    }

    pub(super) fn remember_window_size(&mut self, window: &Window) {
        if window.is_maximized() {
            return;
        }
        let bounds = window.bounds();
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        if width < 700.0 || height < 400.0 {
            return;
        }
        let changed = self
            .last_window_size
            .map(|(old_width, old_height)| {
                (old_width - width).abs() > 2.0 || (old_height - height).abs() > 2.0
            })
            .unwrap_or(true);
        if !changed || self.last_window_save.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_window_size = Some((width, height));
        self.last_window_save = Instant::now();
        self.settings.window_width = Some(width);
        self.settings.window_height = Some(height);
        self.save_settings();
    }

    pub(super) fn open_custom_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = cx.new(|cx| TextField::new("", "id (lowercase)", false, cx));
        let name = cx.new(|cx| TextField::new("", "display name", false, cx));
        let bin = cx.new(|cx| TextField::new("", "executable on PATH", false, cx));
        let args = cx.new(|cx| TextField::new("", "extra args (optional)", false, cx));
        name.read(cx).focus(window);
        self.custom_agent_form = Some(CustomAgentForm {
            id,
            name,
            bin,
            args,
            error: None,
        });
        cx.notify();
    }

    pub(super) fn save_custom_agent(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.custom_agent_form.as_ref() else {
            return;
        };
        let id = form.id.read(cx).value().trim().to_string();
        let name = form.name.read(cx).value().trim().to_string();
        let bin = form.bin.read(cx).value().trim().to_string();
        let args = tokenize_args(form.args.read(cx).value());
        let mut definition = AgentDefinition::new(id, name, bin);
        definition.args = args;
        match validate_definition(definition) {
            Ok(definition) => {
                if let Some(existing) = self
                    .settings
                    .agents
                    .iter_mut()
                    .find(|existing| existing.id == definition.id)
                {
                    *existing = definition;
                } else {
                    self.settings.agents.push(definition);
                }
                self.settings.agents =
                    cob_agent::normalize_list(std::mem::take(&mut self.settings.agents));
                self.save_settings();
                self.custom_agent_form = None;
                self.scan_agents(cx);
            }
            Err(field) => {
                if let Some(form) = self.custom_agent_form.as_mut() {
                    form.error = Some(format!("Invalid {} value.", field.as_str()));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn save_settings(&mut self) {
        if let Err(error) = self.settings.save(&self.settings_path) {
            self.error = Some(format!("cannot save settings: {error}"));
        }
    }

    pub(super) fn apply_excludes(&mut self, cx: &mut Context<Self>) {
        self.settings.exclude = self
            .exclude_input
            .read(cx)
            .value()
            .split(',')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_string)
            .collect();
        if let Some(fs) = self.fs.as_mut() {
            fs.set_excludes(self.settings.exclude.clone());
        }
        for pane in self.panes.values_mut() {
            if let Some(fs) = pane.remote_fs.as_mut() {
                fs.set_excludes(self.settings.exclude.clone());
            }
        }
        self.save_settings();
        self.file_tree.explorer.set_nodes(Vec::new());
        self.reload_tree();
        if self.active_remote().is_some() {
            self.reload_remote_tree(cx);
        }
        self.file_search.results.clear();
        self.file_search.index = 0;
        self.file_search.error = None;
        cx.notify();
    }

    pub(super) fn editor_width_max(&self, viewport_width: f32) -> f32 {
        let sidebar = if self.sidebar_open {
            self.settings.sidebar_width
        } else {
            0.0
        };
        let dock = DOCK_RAIL_WIDTH
            + if self.show_dock {
                self.settings.dock_width + SPLITTER_WIDTH
            } else {
                0.0
            };
        (viewport_width - sidebar - SPLITTER_WIDTH - dock - SPLITTER_WIDTH - MIN_TERMINAL_WIDTH)
            .clamp(320.0, 1200.0)
    }

    pub(super) fn editor_panel_width(&self, viewport_width: f32) -> f32 {
        self.settings
            .editor_width
            .clamp(320.0, self.editor_width_max(viewport_width))
    }

    pub(super) fn dock_width_max(&self, viewport_width: f32) -> f32 {
        let sidebar = if self.sidebar_open {
            self.settings.sidebar_width
        } else {
            0.0
        };
        let editor = if self.editors.is_empty() {
            0.0
        } else {
            self.settings.editor_width.clamp(320.0, 1200.0)
        };
        (viewport_width
            - sidebar
            - SPLITTER_WIDTH
            - editor
            - SPLITTER_WIDTH
            - DOCK_RAIL_WIDTH
            - SPLITTER_WIDTH
            - MIN_TERMINAL_WIDTH)
            .clamp(240.0, 560.0)
    }

    pub(super) fn dock_panel_width(&self, viewport_width: f32) -> f32 {
        self.settings
            .dock_width
            .clamp(240.0, self.dock_width_max(viewport_width))
    }

    pub(super) fn settings_toggle_row(
        &self,
        id: &'static str,
        label: String,
        active: bool,
        option: SettingsToggle,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .py_0p5()
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.toggle_settings_option(option, cx);
            }))
            .child(
                div()
                    .w(px(24.0))
                    .text_xs()
                    .text_color(rgba(if active {
                        theme::accent()
                    } else {
                        theme::muted()
                    }))
                    .child(if active { "[x]" } else { "[ ]" }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::text_secondary()))
                    .child(label),
            )
            .into_any_element()
    }

    pub(super) fn toggle_settings_option(
        &mut self,
        option: SettingsToggle,
        cx: &mut Context<Self>,
    ) {
        match option {
            SettingsToggle::ConfirmDelete => {
                self.settings.explorer.confirm_delete = !self.settings.explorer.confirm_delete;
            }
            SettingsToggle::AutoReveal => {
                self.settings.explorer.auto_reveal = !self.settings.explorer.auto_reveal;
            }
            SettingsToggle::FileNesting => {
                self.settings.explorer.file_nesting = !self.settings.explorer.file_nesting;
                self.apply_explorer_settings();
            }
            SettingsToggle::FileNestingExpand => {
                self.settings.explorer.file_nesting_expand =
                    !self.settings.explorer.file_nesting_expand;
                self.apply_explorer_settings();
            }
            SettingsToggle::PreviewTabs => {
                self.settings.editor.preview_tabs = !self.settings.editor.preview_tabs;
            }
            SettingsToggle::DetectEncoding => {
                self.settings.editor.detect_encoding = !self.settings.editor.detect_encoding;
            }
            SettingsToggle::HotExit => {
                self.settings.editor.hot_exit = !self.settings.editor.hot_exit;
            }
            SettingsToggle::RestoreEditors => {
                self.settings.editor.restore_open_editors =
                    !self.settings.editor.restore_open_editors;
            }
            SettingsToggle::AlwaysShowStaged => {
                self.settings.scm.always_show_staged = !self.settings.scm.always_show_staged;
                self.sync_scm_snapshot();
            }
            SettingsToggle::OpenDiffOnClick => {
                self.settings.scm.open_diff_on_click = !self.settings.scm.open_diff_on_click;
                self.sync_scm_snapshot();
            }
            SettingsToggle::SmartCommit => {
                self.settings.scm.enable_smart_commit = !self.settings.scm.enable_smart_commit;
            }
            SettingsToggle::InputValidation => {
                self.settings.scm.input_validation = !self.settings.scm.input_validation;
            }
            SettingsToggle::AlwaysSignOff => {
                self.settings.scm.always_sign_off = !self.settings.scm.always_sign_off;
            }
            SettingsToggle::DiscardTrash => {
                self.settings.scm.discard_untracked_to_trash =
                    !self.settings.scm.discard_untracked_to_trash;
            }
            SettingsToggle::UseGitignore => {
                self.settings.search.use_gitignore = !self.settings.search.use_gitignore;
                self.rerun_file_search(cx);
            }
        }
        self.save_settings();
        cx.notify();
    }

    pub(super) fn cycle_auto_save(&mut self, cx: &mut Context<Self>) {
        self.settings.editor.auto_save = match self.settings.editor.auto_save {
            AutoSaveMode::AfterDelay => AutoSaveMode::Off,
            AutoSaveMode::Off => AutoSaveMode::OnFocusChange,
            AutoSaveMode::OnFocusChange => AutoSaveMode::OnWindowChange,
            AutoSaveMode::OnWindowChange => AutoSaveMode::AfterDelay,
        };
        self.save_settings();
        cx.notify();
    }

    pub(super) fn cycle_untracked_changes(&mut self, cx: &mut Context<Self>) {
        self.settings.scm.untracked_changes = match self.settings.scm.untracked_changes {
            UntrackedChanges::Mixed => UntrackedChanges::Separate,
            UntrackedChanges::Separate => UntrackedChanges::Hidden,
            UntrackedChanges::Hidden => UntrackedChanges::Mixed,
        };
        self.save_settings();
        self.sync_scm_snapshot();
        cx.notify();
    }

    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = true;
        self.settings_tab = SettingsTab::General;
        self.theme_menu_open = false;
        self.prompt_menu_open = false;
        theme::set_theme(self.settings.theme);
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = false;
        self.theme_menu_open = false;
        self.prompt_menu_open = false;
        cx.notify();
    }

    pub(super) fn select_theme(&mut self, value: Theme, cx: &mut Context<Self>) {
        self.settings.theme = value;
        self.theme_menu_open = false;
        theme::set_theme(value);
        self.save_settings();
        self.repaint_theme(cx);
    }

    pub(super) fn select_shell_prompt(&mut self, value: ShellPrompt, cx: &mut Context<Self>) {
        self.settings.shell_prompt = value;
        self.prompt_menu_open = false;
        if let Some(tools) = &self.starship {
            tools.set_theme(value);
        }
        // This also applies to `System`: the running prompt function checks the
        // disable marker and delegates to the original prompt on this redraw.
        self.refresh_shell_prompt(cx);
        self.save_settings();
        cx.notify();
    }

    /// A shell prompt is redrawn only when the shell prints its next prompt.
    /// Sending one empty line is the safe way to make the change visible in
    /// the active local terminal without restarting it.
    pub(super) fn refresh_shell_prompt(&mut self, cx: &mut Context<Self>) {
        let Some((_, pane_id)) = self.active_ids() else {
            return;
        };
        let Some(pane) = self.panes.get(&pane_id) else {
            return;
        };
        if pane.kind != SessionKind::Local {
            return;
        }
        pane.session.write(b"\r");
        pane.view.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn starship_launch(&self) -> Option<cob_session::StarshipLaunch> {
        // Keep the integration attached even in System mode: the marker file
        // makes the running prompt delegate to the original prompt, and lets a
        // System shell switch back to Starship later without being restarted.
        self.starship.as_ref().map(|tools| tools.launch())
    }

    pub(super) fn prompt_label(&self, value: ShellPrompt) -> String {
        if value == ShellPrompt::System {
            return self.tr("System default", "系统默认");
        }
        starship::preset(value)
            .map(|preset| self.tr(preset.label_en, preset.label_zh))
            .unwrap_or_else(|| self.tr("Starship", "Starship"))
    }

    pub(super) fn repaint_theme(&mut self, cx: &mut Context<Self>) {
        for pane in self.panes.values() {
            pane.view.update(cx, |_, cx| cx.notify());
        }
        for space in self.spaces.values() {
            for pane in space.panes.values() {
                pane.view.update(cx, |_, cx| cx.notify());
            }
        }
        cx.notify();
    }
    pub(super) fn settings_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.settings_tab;
        let tab = |label: String, value: SettingsTab| {
            div()
                .id(SharedString::from(format!("settings-tab-{label}")))
                .px_2()
                .py_1()
                .rounded_sm()
                .text_xs()
                .text_color(rgba(if active == value {
                    theme::text()
                } else {
                    theme::muted()
                }))
                .when(active == value, |this| this.bg(rgba(theme::selected())))
                .cursor_pointer()
                .hover(|style| style.text_color(rgba(theme::text())))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.settings_tab = value;
                    this.theme_menu_open = false;
                    this.prompt_menu_open = false;
                    cx.notify();
                }))
                .child(label)
        };

        let body = match self.settings_tab {
            SettingsTab::General => {
                let language = self.settings.language;
                let font_size = self.settings.font_size;
                let shell_prompt = self.settings.shell_prompt;
                let prompt_open = self.prompt_menu_open;
                let starship_ready = self.starship.is_some();
                let current = theme::spec(self.settings.theme);
                let menu_open = self.theme_menu_open;

                let mut prompt_options = Vec::new();
                for value in ShellPrompt::ALL {
                    let selected = value == shell_prompt;
                    prompt_options.push(
                        div()
                            .id(SharedString::from(format!("prompt-option-{}", value.key())))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(selected, |this| this.bg(rgba(theme::accent_bg())))
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.select_shell_prompt(value, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(rgba(if selected {
                                        theme::accent()
                                    } else {
                                        theme::text()
                                    }))
                                    .child(self.prompt_label(value)),
                            )
                            .when(selected, |this| {
                                this.child(
                                    div().text_xs().text_color(rgba(theme::accent())).child("✓"),
                                )
                            })
                            .into_any_element(),
                    );
                }

                let mut options = Vec::new();
                for spec in &theme::CATALOG {
                    let value = spec.theme;
                    let selected = value == self.settings.theme;
                    let scheme = match spec.scheme {
                        theme::Scheme::Dark => self.tr("Dark", "深色"),
                        theme::Scheme::Light => self.tr("Light", "浅色"),
                    };
                    options.push(
                        div()
                            .id(SharedString::from(format!("theme-option-{}", value.key())))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(selected, |this| this.bg(rgba(theme::accent_bg())))
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.select_theme(value, cx);
                            }))
                            .child(div().size(px(8.0)).rounded_full().bg(rgba(spec.accent)))
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(rgba(if selected {
                                        theme::accent()
                                    } else {
                                        theme::text()
                                    }))
                                    .child(spec.name),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(scheme),
                            )
                            .when(selected, |this| {
                                this.child(
                                    div().text_xs().text_color(rgba(theme::accent())).child("✓"),
                                )
                            })
                            .into_any_element(),
                    );
                }

                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("LANGUAGE", "语言")))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(seg_button(
                                        "English".to_string(),
                                        language == Language::En,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.settings.language = Language::En;
                                            this.theme_menu_open = false;
                                            this.save_settings();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_button(
                                        "中文".to_string(),
                                        language == Language::Zh,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.settings.language = Language::Zh;
                                            this.theme_menu_open = false;
                                            this.save_settings();
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("THEME", "主题")))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .child(
                                        div()
                                            .id("theme-select")
                                            .w_full()
                                            .h(px(32.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .rounded_md()
                                            .bg(rgba(theme::input_bg()))
                                            .border_1()
                                            .border_color(rgba(if menu_open {
                                                theme::accent_border()
                                            } else {
                                                theme::border_strong()
                                            }))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgba(theme::hover())))
                                            .on_click(cx.listener(
                                                |this, _event, _window, cx| {
                                                    this.theme_menu_open =
                                                        !this.theme_menu_open;
                                                    this.prompt_menu_open = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .size(px(8.0))
                                                    .rounded_full()
                                                    .bg(rgba(current.accent)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_sm()
                                                    .text_color(rgba(theme::text()))
                                                    .child(current.name),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgba(theme::muted()))
                                                    .child(if menu_open { "▴" } else { "▾" }),
                                            ),
                                    )
                                    .when(menu_open, |this| {
                                        this.child(deferred(
                                            div()
                                                .id("theme-menu")
                                                .occlude()
                                                .absolute()
                                                .top(px(36.0))
                                                .left_0()
                                                .w_full()
                                                .max_h(px(240.0))
                                                .overflow_y_scroll()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(rgba(theme::border_strong()))
                                                .bg(rgba(theme::panel()))
                                                .p_1()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .children(options),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(format!(
                                        "{} · {}",
                                        self.tr("applied immediately", "选择后立即生效"),
                                        self.tr("also recolors the terminal", "同时重设终端配色")
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("TERMINAL FONT SIZE", "终端字号")))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgba(theme::border_strong()))
                                            .bg(rgba(theme::input_bg()))
                                            .child(stepper_button(
                                                "font-smaller",
                                                "−",
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.settings.font_size =
                                                        (this.settings.font_size - 1.0).max(10.0);
                                                    this.apply_font_size(cx);
                                                    this.save_settings();
                                                    cx.notify();
                                                }),
                                            ))
                                            .child(
                                                div()
                                                    .w(px(58.0))
                                                    .text_center()
                                                    .text_sm()
                                                    .text_color(rgba(theme::text()))
                                                    .child(format!("{font_size:.0} px")),
                                            )
                                            .child(stepper_button(
                                                "font-larger",
                                                "+",
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.settings.font_size =
                                                        (this.settings.font_size + 1.0).min(22.0);
                                                    this.apply_font_size(cx);
                                                    this.save_settings();
                                                    cx.notify();
                                                }),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .font_family(TERMINAL_FONT_FAMILY)
                                            .text_size(px(font_size))
                                            .text_color(rgba(theme::text_secondary()))
                                            .child(format!("Aa {}", cob_brand::NAME)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr(
                                "FILES EXCLUDE",
                                "文件排除",
                            )))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().flex_1().child(self.exclude_input.clone()))
                                    .child(
                                        div()
                                            .id("apply-excludes")
                                            .px_3()
                                            .py_2()
                                            .rounded_md()
                                            .bg(rgba(theme::accent_bg()))
                                            .border_1()
                                            .border_color(rgba(theme::accent_border()))
                                            .text_sm()
                                            .text_color(rgba(theme::accent()))
                                            .cursor_pointer()
                                            .on_click(cx.listener(
                                                |this, _event, _window, cx| {
                                                    this.apply_excludes(cx);
                                                },
                                            ))
                                            .child(self.tr("Apply", "应用")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(self.tr(
                                        "Comma-separated gitignore patterns; hides matches from FILES and filename search.",
                                        "逗号分隔的 gitignore 模式；FILES 与文件名搜索会隐藏匹配项。",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr(
                                "EDITOR & SOURCE CONTROL",
                                "编辑器与源代码管理",
                            )))
                            .child(
                                div()
                                    .id("setting-auto-save")
                                    .py_0p5()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cycle_auto_save(cx);
                                    }))
                                    .child(
                                        div()
                                            .w(px(24.0))
                                            .text_xs()
                                            .text_color(rgba(theme::accent()))
                                            .child("↻"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgba(theme::text_secondary()))
                                            .child(format!(
                                                "{}: {}",
                                                self.tr("auto save", "自动保存"),
                                                match self.settings.editor.auto_save {
                                                    AutoSaveMode::Off => self.tr("off", "关闭"),
                                                    AutoSaveMode::AfterDelay =>
                                                        self.tr("after delay", "延迟后"),
                                                    AutoSaveMode::OnFocusChange =>
                                                        self.tr("on focus change", "焦点变化时"),
                                                    AutoSaveMode::OnWindowChange =>
                                                        self.tr("on window change", "窗口失焦时"),
                                                }
                                            )),
                                    ),
                            )
                            .child(self.settings_toggle_row(
                                "setting-confirm-delete",
                                self.tr("confirm before delete", "删除前确认"),
                                self.settings.explorer.confirm_delete,
                                SettingsToggle::ConfirmDelete,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-auto-reveal",
                                self.tr("auto reveal the active file", "自动定位当前文件"),
                                self.settings.explorer.auto_reveal,
                                SettingsToggle::AutoReveal,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-file-nesting",
                                self.tr("group related files (file nesting)", "文件嵌套分组"),
                                self.settings.explorer.file_nesting,
                                SettingsToggle::FileNesting,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-file-nesting-expand",
                                self.tr("expand nested files", "展开嵌套文件"),
                                self.settings.explorer.file_nesting_expand,
                                SettingsToggle::FileNestingExpand,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-preview-tabs",
                                self.tr("preview tabs on single click", "单击打开预览标签"),
                                self.settings.editor.preview_tabs,
                                SettingsToggle::PreviewTabs,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-detect-encoding",
                                self.tr("detect BOM / UTF-16 on open", "打开时检测 BOM / UTF-16"),
                                self.settings.editor.detect_encoding,
                                SettingsToggle::DetectEncoding,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-hot-exit",
                                self.tr("hot exit (restore dirty buffers)", "热退出（恢复未保存内容）"),
                                self.settings.editor.hot_exit,
                                SettingsToggle::HotExit,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-restore-editors",
                                self.tr("restore open editors per workspace", "按工作区恢复打开的文件"),
                                self.settings.editor.restore_open_editors,
                                SettingsToggle::RestoreEditors,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-open-diff",
                                self.tr("open diff on resource click", "单击资源打开差异"),
                                self.settings.scm.open_diff_on_click,
                                SettingsToggle::OpenDiffOnClick,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-always-staged",
                                self.tr("always show staged changes", "始终显示已暂存的更改"),
                                self.settings.scm.always_show_staged,
                                SettingsToggle::AlwaysShowStaged,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-smart-commit",
                                self.tr("smart commit", "智能提交"),
                                self.settings.scm.enable_smart_commit,
                                SettingsToggle::SmartCommit,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-input-validation",
                                self.tr("commit message hints", "提交信息提示"),
                                self.settings.scm.input_validation,
                                SettingsToggle::InputValidation,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-sign-off",
                                self.tr("always sign off", "始终添加 sign-off"),
                                self.settings.scm.always_sign_off,
                                SettingsToggle::AlwaysSignOff,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-discard-trash",
                                self.tr("discard untracked to trash", "未跟踪文件丢弃到回收站"),
                                self.settings.scm.discard_untracked_to_trash,
                                SettingsToggle::DiscardTrash,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-use-gitignore",
                                self.tr("search uses .gitignore", "搜索使用 .gitignore"),
                                self.settings.search.use_gitignore,
                                SettingsToggle::UseGitignore,
                                cx,
                            ))
                            .child(
                                div()
                                    .id("setting-untracked")
                                    .py_0p5()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cycle_untracked_changes(cx);
                                    }))
                                    .child(
                                        div()
                                            .w(px(24.0))
                                            .text_xs()
                                            .text_color(rgba(theme::accent()))
                                            .child("↻"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgba(theme::text_secondary()))
                                            .child(format!(
                                                "{}: {}",
                                                self.tr("untracked files", "未跟踪文件"),
                                                match self.settings.scm.untracked_changes {
                                                    UntrackedChanges::Mixed => "mixed",
                                                    UntrackedChanges::Separate => "separate",
                                                    UntrackedChanges::Hidden => "hidden",
                                                }
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("SHELL THEME", "Shell 主题")))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .child(
                                        div()
                                            .id("prompt-select")
                                            .w_full()
                                            .h(px(32.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .rounded_md()
                                            .bg(rgba(theme::input_bg()))
                                            .border_1()
                                            .border_color(rgba(if prompt_open {
                                                theme::accent_border()
                                            } else {
                                                theme::border_strong()
                                            }))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgba(theme::hover())))
                                            .on_click(cx.listener(
                                                |this, _event, _window, cx| {
                                                    this.prompt_menu_open =
                                                        !this.prompt_menu_open;
                                                    this.theme_menu_open = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_sm()
                                                    .text_color(rgba(theme::text()))
                                                    .child(self.prompt_label(shell_prompt)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgba(theme::muted()))
                                                    .child(if prompt_open { "▴" } else { "▾" }),
                                            ),
                                    )
                                    .when(prompt_open, |this| {
                                        this.child(deferred(
                                            div()
                                                .id("prompt-menu")
                                                .occlude()
                                                .absolute()
                                                .bottom(px(36.0))
                                                .left_0()
                                                .w_full()
                                                .max_h(px(300.0))
                                                .overflow_y_scroll()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(rgba(theme::border_strong()))
                                                .bg(rgba(theme::panel()))
                                                .p_1()
                                                .flex()
                                                .flex_col()
                                                .gap_0p5()
                                                .children(prompt_options),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if starship_ready {
                                        theme::faint()
                                    } else {
                                        theme::danger()
                                    }))
                                    .child(if starship_ready {
                                        self.tr(
                                            "Starship 1.27.0 · official presets · bundled Nerd Font · refreshes the current local terminal",
                                            "Starship 1.27.0 · 官方预设 · 内置 Nerd Font · 切换后立即刷新当前本地终端",
                                        )
                                    } else {
                                        self.tr(
                                            "Starship is unavailable; using the system prompt.",
                                            "Starship 组件不可用，当前回退系统提示符。",
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div().text_xs().text_color(rgba(theme::faint())).child(
                            self.tr(
                                "UI language covers the main window, Settings, dialogs, files, editor, Git and SSH controls.",
                                "界面语言覆盖主窗口、设置、对话框、文件树、编辑器、Git 与 SSH 控件。",
                            ),
                        ),
                    )
                    .into_any_element()
            }
            SettingsTab::Agents => {
                let mut rows = Vec::new();
                for view in &self.agents {
                    let definition = &view.agent.definition;
                    let id = definition.id.clone();
                    let disabled = self.settings.disabled(&id);
                    let installed = view.installed;
                    let enabled = installed && !disabled;
                    rows.push(
                        div()
                            .id(SharedString::from(format!("setting-agent-{id}")))
                            .px_2()
                            .py_2()
                            .rounded_md()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                let next = !this.settings.disabled(&id);
                                this.settings.set_disabled(&id, next);
                                this.save_settings();
                                this.scan_agents(cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgba(if enabled {
                                        theme::accent()
                                    } else {
                                        theme::muted()
                                    }))
                                    .child(if enabled { "[x]" } else { "[ ]" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(rgba(if installed {
                                        theme::text()
                                    } else {
                                        theme::dim()
                                    }))
                                    .child(definition.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if installed {
                                        theme::muted()
                                    } else {
                                        theme::danger()
                                    }))
                                    .child(if installed {
                                        view.version
                                            .clone()
                                            .unwrap_or_else(|| "installed".to_string())
                                    } else {
                                        "not installed".to_string()
                                    }),
                            )
                            .into_any_element(),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows)
                    .child(
                        div()
                            .id("add-custom-agent")
                            .pt_2()
                            .text_xs()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.theme_menu_open = false;
                                this.open_custom_agent(window, cx);
                            }))
                            .child(self.tr("+ Register custom agent", "+ 注册自定义 Agent")),
                    )
                    .when(self.agents.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::muted()))
                                .child(self.tr("No agents discovered yet.", "还没有发现 Agent。")),
                        )
                    })
                    .into_any_element()
            }
            SettingsTab::Shortcuts => {
                let mut rows = Vec::new();
                for (key, value) in &self.settings.shortcuts {
                    let action = key.clone();
                    let recording = self.recording_shortcut.as_deref() == Some(key.as_str());
                    rows.push(
                        div()
                            .id(SharedString::from(format!("shortcut-{key}")))
                            .flex()
                            .items_center()
                            .py_1()
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.recording_shortcut = Some(action.clone());
                                cx.notify();
                            }))
                            .border_b_1()
                            .border_color(rgba(theme::border()))
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgba(theme::muted()))
                                    .child(key.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if recording {
                                        theme::warn()
                                    } else {
                                        theme::accent()
                                    }))
                                    .child(if recording {
                                        self.tr("press keys…", "按下快捷键…")
                                    } else {
                                        value.clone()
                                    }),
                            )
                            .into_any_element(),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .children(rows)
                    .child(
                        div()
                            .pt_2()
                            .text_xs()
                            .text_color(rgba(theme::faint()))
                            .child(self.tr(
                            "Click a shortcut, then press the new key combination. Esc cancels.",
                            "点击一个快捷键，然后按下新的组合键；Esc 取消。",
                        )),
                    )
                    .into_any_element()
            }
            SettingsTab::About => div()
                .flex()
                .flex_col()
                .gap_2()
                .text_sm()
                .child(div().child(format!("{} {}", cob_brand::NAME, cob_brand::VERSION)))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .child("Rust 2024 · GPUI · alacritty_terminal · russh"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .child(format!(
                            "theme: {}\nstate: {}\nsettings: {}",
                            theme::name(self.settings.theme),
                            self.state_path.display(),
                            self.settings_path.display()
                        )),
                )
                .into_any_element(),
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
                    .w(px(640.0))
                    .max_h(px(600.0))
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
                                    .child(self.tr("Settings", "设置")),
                            )
                            .child(
                                div()
                                    .id("settings-close")
                                    .px_1()
                                    .text_xs()
                                    .text_color(rgba(theme::muted()))
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgba(theme::text())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.close_settings(cx);
                                    }))
                                    .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(tab(self.tr("General", "通用"), SettingsTab::General))
                            .child(tab(self.tr("Agents", "Agent"), SettingsTab::Agents))
                            .child(tab(self.tr("Shortcuts", "快捷键"), SettingsTab::Shortcuts))
                            .child(tab(self.tr("About", "关于"), SettingsTab::About)),
                    )
                    .child(
                        div()
                            .id("settings-body")
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .pt_2()
                            .child(body),
                    ),
            )
            .into_any_element()
    }
}
