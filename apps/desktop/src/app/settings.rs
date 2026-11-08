//! Settings: persistence, theme and prompt, toggles, and the settings modal.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

/// Resolve a theme's `font_family` against the text system.
///
/// A theme may name any installed family; when it is missing the bundled Nerd
/// Font is used and the second element carries the requested name so the
/// settings page can say so instead of failing silently. It is a free function
/// because the window that resolves the startup theme does not exist yet.
pub(super) fn resolve_theme_font(
    theme: &theme::ThemeSnapshot,
    cx: &gpui::App,
) -> (SharedString, Option<SharedString>) {
    let fallback = SharedString::from(TERMINAL_FONT_FAMILY);
    let Some(name) = theme.font_family() else {
        return (fallback, None);
    };
    let installed = cx
        .text_system()
        .all_font_names()
        .iter()
        .any(|font| font == name);
    if installed {
        return (SharedString::from(name.to_string()), None);
    }
    log::warn!(
        "theme: font family {name:?} is not installed; falling back to {TERMINAL_FONT_FAMILY}"
    );
    (fallback, Some(SharedString::from(name.to_string())))
}

impl CobDeckApp {
    /// The terminal style the current theme and settings ask for.
    pub(super) fn terminal_style(&self) -> TerminalStyle {
        TerminalStyle::from_theme(
            &self.theme,
            self.terminal_font.clone(),
            self.settings.font_size,
        )
    }

    pub(super) fn apply_font_size(&mut self, cx: &mut Context<Self>) {
        self.apply_terminal_style(cx);
    }

    /// Push the current style to every pane, including stashed workspaces.
    fn apply_terminal_style(&mut self, cx: &mut Context<Self>) {
        let style = self.terminal_style();
        for pane in self.panes.values() {
            pane.view
                .update(cx, |view, cx| view.apply_style(style.clone(), cx));
        }
        for space in self.spaces.values() {
            for pane in space.panes.values() {
                pane.view
                    .update(cx, |view, cx| view.apply_style(style.clone(), cx));
            }
        }
    }

    /// Resolve the theme's `font_family` against the text system and apply it.
    fn resolve_terminal_font(&mut self, cx: &Context<Self>) {
        let (font, missing) = resolve_theme_font(&self.theme, cx);
        self.terminal_font = font;
        self.theme_font_missing = missing;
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
            if self.startup_remote.is_none() {
                self.record_last_session();
            }
            self.reload_tree(cx);
            if self.active_remote().is_some() {
                self.reload_tree(cx);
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
                // Build the message before borrowing the form mutably.
                let message = format!(
                    "{}: {}",
                    self.tr("Invalid value", "无效的值"),
                    field.as_str()
                );
                if let Some(form) = self.custom_agent_form.as_mut() {
                    form.error = Some(message);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn save_settings(&mut self) {
        // Another window may have changed settings after this one loaded them.
        // Merge before writing so a window resize does not erase them.
        if let Some(disk) = AppSettings::load_for_merge(&self.settings_path) {
            self.settings
                .merge_foreign_changes(&disk, &self.settings_baseline);
        }
        self.apply_remote_excludes();
        let settings_path = self.settings_path.clone();
        match self.settings.save(&settings_path) {
            Ok(()) => self.settings_baseline = self.settings.clone(),
            Err(error) => {
                self.error = Some(format!(
                    "{}: {error}",
                    self.tr("cannot save settings", "无法保存设置")
                ))
            }
        }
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
        kit::row(div().id(id), &self.theme, kit::RowProps::list())
            .gap_2()
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.toggle_settings_option(option, cx);
            }))
            .child(kit::toggle(div(), &self.theme, active))
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.text_secondary))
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
            SettingsToggle::PreviewTabs => {
                self.settings.editor.preview_tabs = !self.settings.editor.preview_tabs;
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

    pub(super) fn request_settings_reset(&mut self, target: SettingsReset, cx: &mut Context<Self>) {
        // Opening the dialog ends shortcut recording; the next key must reach
        // the dialog, not the recorder.
        self.recording_shortcut = None;
        self.pending_settings_reset = Some(target);
        cx.notify();
    }

    pub(super) fn cancel_settings_reset(&mut self, cx: &mut Context<Self>) {
        self.pending_settings_reset = None;
        cx.notify();
    }

    pub(super) fn confirm_settings_reset(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.pending_settings_reset.take() else {
            return;
        };
        match target {
            SettingsReset::EditorScm => self.apply_editor_scm_defaults(cx),
            SettingsReset::Shortcuts => self.apply_default_shortcuts(cx),
        }
        cx.notify();
    }

    /// The settings page exposes only the day-to-day editor/SCM switches. This
    /// puts every one of them (including values edited by hand in
    /// `settings.json`) back to the shipped default in one click.
    fn apply_editor_scm_defaults(&mut self, cx: &mut Context<Self>) {
        self.settings.editor = cob_config::EditorSettings::default();
        self.settings.scm = cob_config::ScmSettings::default();
        let explorer = cob_config::ExplorerSettings::default();
        self.settings.explorer.confirm_delete = explorer.confirm_delete;
        self.settings.explorer.auto_reveal = explorer.auto_reveal;
        self.settings.search.use_gitignore = cob_config::SearchSettings::default().use_gitignore;
        self.save_settings();
        self.sync_scm_snapshot();
        self.rerun_file_search(cx);
        cx.notify();
    }

    fn apply_default_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.settings.shortcuts = cob_config::default_shortcuts();
        self.recording_shortcut = None;
        self.save_settings();
        cx.notify();
    }

    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = true;
        self.settings_tab = SettingsTab::General;
        self.theme_menu_open = false;
        self.prompt_menu_open = false;
        self.refresh_themes(cx);
    }

    /// Opening the settings page is the reload point for theme files: one
    /// directory fingerprint comparison, no watcher thread. An unchanged
    /// directory keeps the current revision (no cache invalidation); a changed
    /// one reloads the catalogue and re-applies the selected theme, falling
    /// back to the default when that file was removed or broken.
    fn refresh_themes(&mut self, cx: &mut Context<Self>) {
        match theme::reload_if_changed(&self.settings.theme) {
            Some(snapshot) => self.install_theme(snapshot, cx),
            None => self.apply_theme(cx),
        }
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = false;
        self.theme_menu_open = false;
        self.prompt_menu_open = false;
        cx.notify();
    }

    pub(super) fn select_theme(&mut self, value: ThemeId, cx: &mut Context<Self>) {
        self.settings.theme = value;
        self.theme_menu_open = false;
        self.apply_theme(cx);
        self.save_settings();
    }

    /// Apply the theme named by settings. The single entry point for a theme
    /// change: installs the snapshot, hands the new ANSI palette to every
    /// session actor (they resolve cell colours) and repaints the window.
    pub(super) fn apply_theme(&mut self, cx: &mut Context<Self>) {
        let snapshot = theme::set_theme_id(&self.settings.theme);
        self.install_theme(snapshot, cx);
    }

    fn install_theme(
        &mut self,
        snapshot: std::sync::Arc<theme::ThemeSnapshot>,
        cx: &mut Context<Self>,
    ) {
        let changed = self.theme.revision != snapshot.revision;
        self.theme = snapshot;
        if changed {
            // Palette, font, inset and scrollbar width reach the panes
            // together; `TerminalView::apply_style` pushes the palette to the
            // session actor, so there is one path for a theme change.
            self.resolve_terminal_font(cx);
            self.apply_terminal_style(cx);
        }
        cx.notify();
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

    /// One row of the theme dropdown. Shared by the built-in and user groups so
    /// the two lists cannot drift (id, swatch, scheme, check mark).
    fn theme_option_row(
        &self,
        theme_data: &cob_theme::ThemeData,
        cx: &Context<Self>,
    ) -> AnyElement {
        let value = theme_data.id.clone();
        let selected = value == self.settings.theme;
        let scheme = match theme_data.scheme {
            theme::Scheme::Dark => self.tr("Dark", "深色"),
            theme::Scheme::Light => self.tr("Light", "浅色"),
        };
        let accent = theme_data.palette.accent;
        let name = theme_data.name.clone();
        kit::row(
            div().id(SharedString::from(format!(
                "theme-option-{}",
                theme_data.id
            ))),
            &self.theme,
            kit::RowProps::list(),
        )
        .rounded(px(self.theme.metrics().radius_sm))
        .gap_2()
        .when(selected, |this| this.bg(rgba(self.theme.accent_bg)))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            cx.stop_propagation();
            this.select_theme(value.clone(), cx);
        }))
        .child(div().size(px(8.0)).rounded_full().bg(rgba(accent)))
        .child(
            div()
                .flex_1()
                .text_sm()
                .text_color(rgba(if selected {
                    self.theme.accent
                } else {
                    self.theme.text
                }))
                .child(name),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgba(self.theme.faint))
                .child(scheme),
        )
        .when(selected, |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.accent))
                    .child("✓"),
            )
        })
        .into_any_element()
    }

    pub(super) fn settings_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.settings_tab;
        let tab = |label: String, value: SettingsTab| {
            kit::section_tab(
                div().id(SharedString::from(format!("settings-tab-{label}"))),
                &self.theme,
                active == value,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.settings_tab = value;
                this.theme_menu_open = false;
                this.prompt_menu_open = false;
                if value == SettingsTab::Agents {
                    // Pick up agents installed since launch when the tab is
                    // opened; the Refresh button forces it again.
                    this.scan_agents(cx);
                }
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
                let current_accent = self.theme.accent;
                let current_name = self.theme.data.name.clone();
                let (theme_errors, theme_warnings) = theme::diagnostics();
                let theme_problem = if !theme_errors.is_empty() {
                    Some(format!(
                        "{} ({})",
                        self.tr(
                            "some theme files could not be loaded",
                            "部分主题文件无法加载"
                        ),
                        theme_errors.len()
                    ))
                } else if !theme_warnings.is_empty() {
                    Some(format!(
                        "{} ({})",
                        self.tr("some theme files have warnings", "部分主题文件有警告"),
                        theme_warnings.len()
                    ))
                } else {
                    None
                };
                // One line per diagnostic, with the file path the parser saw.
                // The list is only built while the details are open.
                let details_open = self.theme_details_open;
                let diagnostics: Vec<String> =
                    theme_errors
                        .iter()
                        .map(|error| format!("error · {}: {}", error.path, error.message))
                        .chain(theme_warnings.iter().map(|warning| {
                            format!("warning · {}: {}", warning.path, warning.message)
                        }))
                        .collect();
                let diagnostics_copy = diagnostics.join("\n");
                let themes_dir = theme::directory();
                let menu_open = self.theme_menu_open;

                let mut prompt_options = Vec::new();
                for value in ShellPrompt::ALL {
                    let selected = value == shell_prompt;
                    prompt_options.push(
                        kit::row(
                            div().id(SharedString::from(format!("prompt-option-{}", value.key()))),
                            &self.theme,
                            kit::RowProps::list(),
                        )
                        .rounded(px(self.theme.metrics().radius_sm))
                        .gap_2()
                        .when(selected, |this| this.bg(rgba(self.theme.accent_bg)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.select_shell_prompt(value, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(rgba(if selected {
                                    self.theme.accent
                                } else {
                                    self.theme.text
                                }))
                                .child(self.prompt_label(value)),
                        )
                        .when(selected, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(self.theme.accent))
                                    .child("✓"),
                            )
                        })
                        .into_any_element(),
                    );
                }

                let mut options = Vec::new();
                // Built-in themes and user `themes/*.toml` files are shown in
                // separate groups: the same list, but the user group answers
                // "is my file actually being picked up?" at a glance.
                let catalog = theme::catalog();
                let builtin: Vec<_> = catalog
                    .iter()
                    .filter(|theme_data| !theme_data.id.is_user())
                    .collect();
                let user: Vec<_> = catalog
                    .iter()
                    .filter(|theme_data| theme_data.id.is_user())
                    .collect();
                let group_header = |label: String| {
                    div()
                        .px_2()
                        .pt_1()
                        .text_xs()
                        .text_color(rgba(self.theme.faint))
                        .child(label)
                        .into_any_element()
                };
                options.push(group_header(self.tr("BUILT-IN", "内置")));
                for theme_data in builtin {
                    options.push(self.theme_option_row(theme_data, cx));
                }
                options.push(group_header(self.tr("USER", "用户")));
                if user.is_empty() {
                    options.push(
                        div()
                            .px_2()
                            .py_1()
                            .whitespace_normal()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(self.tr(
                                "No user themes. Open the themes folder and add a .toml file.",
                                "还没有用户主题。打开主题目录，放入一个 .toml 文件即可。",
                            ))
                            .into_any_element(),
                    );
                }
                for theme_data in user {
                    options.push(self.theme_option_row(theme_data, cx));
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
                            .child(field_label_string(&self.theme, self.tr("LANGUAGE", "语言")))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(seg_button(&self.theme,
                                        "English".to_string(),
                                        language == Language::En,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.settings.language = Language::En;
                                            this.theme_menu_open = false;
                                            this.sync_ssh_secret_tooltip(cx);
                                            this.save_settings();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_button(&self.theme,
                                        "中文".to_string(),
                                        language == Language::Zh,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.settings.language = Language::Zh;
                                            this.theme_menu_open = false;
                                            this.sync_ssh_secret_tooltip(cx);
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
                            .child(field_label_string(&self.theme, self.tr("THEME", "主题")))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .child(
                                        kit::field_trigger(
                                            div().id("theme-select").w_full(),
                                            &self.theme,
                                            menu_open,
                                        )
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
                                                    .bg(rgba(current_accent)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_sm()
                                                    .text_color(rgba(self.theme.text))
                                                    .child(current_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgba(self.theme.muted))
                                                    .child(if menu_open { "▴" } else { "▾" }),
                                            ),
                                    )
                                    .when(menu_open, |this| {
                                        let menu = kit::menu_surface(&self.theme)
                                            .id("theme-menu")
                                            .absolute()
                                            .top(px(36.0))
                                            .left_0()
                                            .w_full()
                                            .max_h(px(240.0))
                                            .overflow_y_scroll()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .children(options);
                                        this.child(deferred(crate::ui::motion::fade_in(
                                            menu,
                                            "theme-menu-enter",
                                            self.enter_animation(),
                                        )))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(self.theme.faint))
                                    .child(format!(
                                        "{} · {}",
                                        self.tr("applied immediately", "选择后立即生效"),
                                        self.tr("also recolors the terminal", "同时重设终端配色")
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        kit::button(
                                            div().id("reload-themes"),
                                            &self.theme,
                                            kit::ButtonKind::Accent,
                                            kit::ButtonSize::Compact,
                                        )
                                            .on_click(cx.listener(
                                                |this, _event, _window, cx| {
                                                    let snapshot =
                                                        theme::reload(&this.settings.theme);
                                                    this.install_theme(snapshot, cx);
                                                },
                                            ))
                                            .child(self.tr("Reload themes", "重新加载主题")),
                                    )
                                    .when_some(themes_dir, |this, dir| {
                                        this.child(
                                            kit::button(
                                                div().id("open-themes-folder"),
                                                &self.theme,
                                                kit::ButtonKind::Secondary,
                                                kit::ButtonSize::Compact,
                                            )
                                            .on_click(cx.listener(move |_this, _event, _window, cx| {
                                                // The folder may not exist yet on a
                                                // fresh profile; create it so the
                                                // file manager opens somewhere.
                                                if let Err(error) =
                                                    std::fs::create_dir_all(&dir)
                                                {
                                                    log::warn!(
                                                        "create themes dir {}: {error}",
                                                        dir.display()
                                                    );
                                                }
                                                if let Err(error) =
                                                    crate::platform::open_directory(&dir)
                                                {
                                                    log::warn!(
                                                        "open themes dir {}: {error}",
                                                        dir.display()
                                                    );
                                                }
                                                cx.notify();
                                            }))
                                            .child(self.tr("Open themes folder", "打开主题目录")),
                                        )
                                    }),
                            )
                            .when_some(theme_problem, |this, problem| {
                                this.child(
                                    div()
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
                                                        .whitespace_normal()
                                                        .text_xs()
                                                        .text_color(rgba(self.theme.warn))
                                                        .child(problem),
                                                )
                                                .when(!diagnostics.is_empty(), |this| {
                                                    this.child(
                                                        kit::button(
                                                            div().id("theme-details-toggle"),
                                                            &self.theme,
                                                            kit::ButtonKind::Ghost,
                                                            kit::ButtonSize::Compact,
                                                        )
                                                        .on_click(cx.listener(
                                                            |this, _event, _window, cx| {
                                                                this.theme_details_open =
                                                                    !this.theme_details_open;
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child(if details_open {
                                                            self.tr("Hide details", "收起详情")
                                                        } else {
                                                            self.tr("Details", "详情")
                                                        }),
                                                    )
                                                }),
                                        )
                                        .when(details_open, |this| {
                                            this.child(
                                                div()
                                                    .id("theme-details")
                                                    .max_h(px(160.0))
                                                    .overflow_y_scroll()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .justify_end()
                                                            .child(
                                                                kit::button(
                                                                    div().id(
                                                                        "theme-details-copy",
                                                                    ),
                                                                    &self.theme,
                                                                    kit::ButtonKind::Ghost,
                                                                    kit::ButtonSize::Compact,
                                                                )
                                                                .on_click(cx.listener(
                                                                    move |_this,
                                                                          _event,
                                                                          _window,
                                                                          cx| {
                                                                        cx.write_to_clipboard(
                                                                            ClipboardItem::new_string(
                                                                                diagnostics_copy
                                                                                    .clone(),
                                                                            ),
                                                                        );
                                                                    },
                                                                ))
                                                                .child(self.tr("Copy", "复制")),
                                                            ),
                                                    )
                                                    .children(diagnostics.iter().map(
                                                        |line| {
                                                            div()
                                                                .whitespace_normal()
                                                                .text_xs()
                                                                .text_color(rgba(
                                                                    self.theme.muted,
                                                                ))
                                                                .child(line.clone())
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(&self.theme, self.tr("SHELL THEME", "Shell 主题")))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .child(
                                        kit::field_trigger(
                                            div().id("prompt-select").w_full(),
                                            &self.theme,
                                            prompt_open,
                                        )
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
                                                    .text_color(rgba(self.theme.text))
                                                    .child(self.prompt_label(shell_prompt)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgba(self.theme.muted))
                                                    .child(if prompt_open { "▴" } else { "▾" }),
                                            ),
                                    )
                                    .when(prompt_open, |this| {
                                        let menu = kit::menu_surface(&self.theme)
                                            .id("prompt-menu")
                                            .absolute()
                                            .top(px(36.0))
                                            .left_0()
                                            .w_full()
                                            .max_h(px(300.0))
                                            .overflow_y_scroll()
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .children(prompt_options);
                                        this.child(deferred(crate::ui::motion::fade_in(
                                            menu,
                                            "prompt-menu-enter",
                                            self.enter_animation(),
                                        )))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if starship_ready {
                                        self.theme.faint
                                    } else {
                                        self.theme.danger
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
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(&self.theme, self.tr("TERMINAL FONT SIZE", "终端字号")))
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
                                            .border_color(rgba(self.theme.border_strong))
                                            .bg(rgba(self.theme.input_bg))
                                            .child(stepper_button(&self.theme,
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
                                                    .text_color(rgba(self.theme.text))
                                                    .child(format!("{font_size:.0} px")),
                                            )
                                            .child(stepper_button(&self.theme,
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
                                            .font_family(self.terminal_font.clone())
                                            .text_size(px(font_size))
                                            .text_color(rgba(self.theme.text_secondary))
                                            .child(format!("Aa {}", cob_brand::NAME)),
                                    )
                                    // The theme decides the terminal font; when
                                    // the requested family is not installed the
                                    // bundled one is used, and this line is the
                                    // only place that says so.
                                    .child({
                                        let font_note = match &self.theme_font_missing {
                                            Some(name) => format!(
                                                "{} \"{name}\" — {} {}",
                                                self.tr("theme font", "主题字体"),
                                                self.tr("not installed, using", "未安装，已回退到"),
                                                self.terminal_font
                                            ),
                                            None => format!(
                                                "{} {}",
                                                self.tr("font:", "字体："),
                                                self.terminal_font
                                            ),
                                        };
                                        div()
                                            .text_xs()
                                            .text_color(rgba(if self.theme_font_missing.is_some() {
                                                self.theme.warn
                                            } else {
                                                self.theme.muted
                                            }))
                                            .child(font_note)
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(&self.theme, self.tr(
                                "EDITOR & SOURCE CONTROL",
                                "编辑器与源代码管理",
                            )))
                            .child(
                                kit::row(
                                    div().id("setting-auto-save"),
                                    &self.theme,
                                    kit::RowProps::list(),
                                )
                                    .gap_2()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cycle_auto_save(cx);
                                    }))
                                    .child(
                                        div()
                                            .w(px(24.0))
                                            .text_xs()
                                            .text_color(rgba(self.theme.accent))
                                            .child("↻"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgba(self.theme.text_secondary))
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
                                "setting-preview-tabs",
                                self.tr("preview tabs on single click", "单击打开预览标签"),
                                self.settings.editor.preview_tabs,
                                SettingsToggle::PreviewTabs,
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
                                    .pt_2()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .text_color(rgba(self.theme.faint))
                                            .child(self.tr(
                                                "Less common options are not exposed; they use the shipped defaults.",
                                                "不常用的选项不开放，使用内置默认值。",
                                            )),
                                    )
                                    .child(
                                        kit::button(
                                            div().id("restore-editor-scm"),
                                            &self.theme,
                                            kit::ButtonKind::Primary,
                                            kit::ButtonSize::Compact,
                                        )
                                            .on_click(cx.listener(|this, _event, _window, cx| {
                                                this.request_settings_reset(
                                                    SettingsReset::EditorScm,
                                                    cx,
                                                );
                                            }))
                                            .child(self.tr("Restore defaults", "恢复默认")),
                                    ),
                            ),
                    )
                    .child(
                        div().text_xs().text_color(rgba(self.theme.faint)).child(
                            self.tr(
                                "UI language covers the main window, Settings, dialogs, files, editor, Git and SSH controls.",
                                "界面语言覆盖主窗口、设置、对话框、文件树、编辑器、Git 与 SSH 控件。",
                            ),
                        ),
                    )
                    .into_any_element()
            }
            SettingsTab::Agents => {
                // A remote window monitors the SSH host, a local window the
                // machine running CobDeck. Show the list the active scan fills
                // instead of the (empty) local list in remote windows.
                let remote = self.is_remote();
                let views = if remote {
                    &self.remote_agents
                } else {
                    &self.agents
                };
                let scanning = if remote {
                    self.remote_agents_scanning
                } else {
                    self.agents_scanning
                };
                let mut rows = Vec::new();
                for view in views {
                    let definition = &view.agent.definition;
                    let id = definition.id.clone();
                    // A saved definition can also carry `enabled: false`; both
                    // flags have to agree or the row could never be turned
                    // back on.
                    let disabled = self.settings.disabled(&id) || !definition.enabled;
                    let installed = view.installed;
                    let enabled = installed && !disabled;
                    rows.push(
                        kit::row(
                            div().id(SharedString::from(format!("setting-agent-{id}"))),
                            &self.theme,
                            kit::RowProps {
                                height: 32.0,
                                ..kit::RowProps::list()
                            },
                        )
                        .rounded(px(self.theme.metrics().radius_md))
                        .gap_2()
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            let defined_disabled = this
                                .settings
                                .agents
                                .iter()
                                .any(|agent| agent.id == id && !agent.enabled);
                            let next = !(this.settings.disabled(&id) || defined_disabled);
                            this.settings.set_disabled(&id, next);
                            if let Some(agent) =
                                this.settings.agents.iter_mut().find(|agent| agent.id == id)
                            {
                                agent.enabled = !next;
                            }
                            this.save_settings();
                            this.scan_agents(cx);
                            cx.notify();
                        }))
                        .child(kit::toggle(div(), &self.theme, enabled))
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(rgba(if installed {
                                    self.theme.text
                                } else {
                                    self.theme.dim
                                }))
                                .child(
                                    definition
                                        .localized_name(matches!(
                                            self.settings.language,
                                            Language::Zh
                                        ))
                                        .to_string(),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgba(if installed {
                                    self.theme.muted
                                } else {
                                    self.theme.danger
                                }))
                                .child(if installed {
                                    view.version.clone().unwrap_or_else(|| {
                                        self.tr("installed", "已安装").to_string()
                                    })
                                } else {
                                    self.tr("not installed", "未安装").to_string()
                                }),
                        )
                        .into_any_element(),
                    );
                }
                div()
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
                                    .text_color(rgba(self.theme.faint))
                                    .child(if scanning {
                                        self.tr(
                                            "Scanning installed agents…",
                                            "正在扫描已安装的 Agent…",
                                        )
                                    } else if remote {
                                        self.tr(
                                            "Agents on the connected SSH host.",
                                            "当前 SSH 主机上的 Agent。",
                                        )
                                    } else {
                                        self.tr(
                                            "Agents installed on this machine.",
                                            "本机已安装的 Agent。",
                                        )
                                    }),
                            )
                            .child(
                                kit::button(
                                    div().id("refresh-agents"),
                                    &self.theme,
                                    kit::ButtonKind::Primary,
                                    kit::ButtonSize::Compact,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.rescan_agents(cx);
                                }))
                                .child(self.tr("Refresh", "刷新")),
                            ),
                    )
                    .children(rows)
                    .child(
                        kit::text_action(
                            div().id("add-custom-agent").pt_2(),
                            &self.theme,
                            kit::ActionTone::Accent,
                        )
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.theme_menu_open = false;
                            this.open_custom_agent(window, cx);
                        }))
                        .child(self.tr("+ Register custom agent", "+ 注册自定义 Agent")),
                    )
                    .when(views.is_empty(), |this| {
                        this.child(div().text_xs().text_color(rgba(self.theme.muted)).child(
                            self.tr(
                                "No agents discovered yet; press Refresh to scan.",
                                "还没有发现 Agent，点击“刷新”重新扫描。",
                            ),
                        ))
                    })
                    .into_any_element()
            }
            SettingsTab::Shortcuts => {
                let mut rows = Vec::new();
                let shortcuts = self.settings.shortcuts.clone();
                for (key, value) in &self.settings.shortcuts {
                    let action = key.clone();
                    let recording = self.recording_shortcut.as_deref() == Some(key.as_str());
                    // Prefix chords ("Ctrl+B c") contain a space and cannot
                    // collide with a single keystroke; two single chords that
                    // are equal would silently shadow each other.
                    let conflict = !recording
                        && !value.contains(' ')
                        && shortcuts
                            .values()
                            .filter(|other| other.eq_ignore_ascii_case(value))
                            .count()
                            > 1;
                    rows.push(
                        kit::row(
                            div().id(SharedString::from(format!("shortcut-{key}"))),
                            &self.theme,
                            kit::RowProps {
                                padding_left: 4.0,
                                padding_right: 4.0,
                                ..kit::RowProps::list()
                            },
                        )
                        .rounded(px(self.theme.metrics().radius_sm))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.recording_shortcut = Some(action.clone());
                            cx.notify();
                        }))
                        .border_b_1()
                        .border_color(rgba(self.theme.border))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(self.theme.muted))
                                .child(key.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgba(if recording || conflict {
                                    self.theme.warn
                                } else {
                                    self.theme.accent
                                }))
                                .child(if recording {
                                    self.tr("press keys…", "按下快捷键…")
                                } else if conflict {
                                    format!("{} (!)", value)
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
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgba(self.theme.faint))
                                    .child(self.tr(
                                        "Click a shortcut, then press the new key combination. Esc cancels.",
                                        "点击一个快捷键，然后按下新的组合键；Esc 取消。",
                                    )),
                            )
                            .child(
                                kit::button(
                                    div().id("restore-shortcuts"),
                                    &self.theme,
                                    kit::ButtonKind::Primary,
                                    kit::ButtonSize::Compact,
                                )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.request_settings_reset(
                                            SettingsReset::Shortcuts,
                                            cx,
                                        );
                                    }))
                                    .child(self.tr("Restore defaults", "恢复默认")),
                            ),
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
                        .text_color(rgba(self.theme.muted))
                        .child("Rust 2024 · GPUI · alacritty_terminal · russh"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.muted))
                        .child(format!(
                            "theme: {}\nstate: {}\nsettings: {}",
                            self.theme.data.name,
                            self.state_path.display(),
                            self.settings_path.display()
                        )),
                )
                .into_any_element(),
        };

        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(640.0))
                    .max_h(px(600.0))
                    .rounded_lg()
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
                                    .child(self.tr("Settings", "设置")),
                            )
                            .child(
                                kit::row_action(
                                    div().id("settings-close"),
                                    &self.theme,
                                    kit::ActionTone::Muted,
                                )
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
                self.enter_animation(),
            ))
            .into_any_element()
    }

    /// Confirmation for the two restore-default buttons. Both rewrite saved
    /// settings immediately, so a stray click must not apply them silently.
    pub(super) fn settings_reset_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(target) = self.pending_settings_reset else {
            return div().into_any_element();
        };
        let (title, body) = match target {
            SettingsReset::EditorScm => (
                self.tr(
                    "Restore editor & source control defaults?",
                    "恢复编辑器与源代码管理默认设置？",
                ),
                self.tr(
                    "Auto save, delete confirmation, reveal, preview tabs, search .gitignore and every hidden editor/SCM value return to their shipped defaults.",
                    "自动保存、删除确认、自动定位、预览标签、搜索 .gitignore，以及未开放的编辑器/Git 选项都会恢复为内置默认值。",
                ),
            ),
            SettingsReset::Shortcuts => (
                self.tr("Restore default shortcuts?", "恢复默认快捷键？"),
                self.tr(
                    "Every shortcut returns to its default key combination. Custom bindings are lost.",
                    "所有快捷键都会恢复为默认组合键，自定义绑定会丢失。",
                ),
            ),
        };
        self.confirm_dialog(
            cx,
            460.0,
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
            "reset-settings-cancel",
            self.tr("Cancel", "取消"),
            |this, _event, _window, cx| this.cancel_settings_reset(cx),
            "reset-settings-confirm",
            self.tr("Confirm", "确认"),
            false,
            |this, _event, _window, cx| this.confirm_settings_reset(cx),
        )
        .into_any_element()
    }
}
