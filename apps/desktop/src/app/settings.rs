//! Settings: persistence, theme, toggles, and the settings modal.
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

/// Idle-timeout presets offered by the Settings row, in seconds. `0` is
/// "never": the 30 s keepalive probe still detects a dead link, so a silent
/// but healthy connection survives indefinitely.
const SSH_IDLE_TIMEOUT_PRESETS: [u64; 5] = [0, 30 * 60, 60 * 60, 4 * 60 * 60, 24 * 60 * 60];

impl CobDeckApp {
    /// The terminal style the current theme and settings ask for.
    pub(super) fn terminal_style(&self) -> TerminalStyle {
        let mut style = TerminalStyle::from_theme(
            &self.theme,
            self.terminal_font.clone(),
            self.settings.font_size,
        );
        style.frosted_panes = self.pane_surface().is_some();
        style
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
        // Sample the platform at a readable rate instead of once per rendered
        // frame; a resize drag still persists within ~700 ms of settling.
        if self.last_window_size_check.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_window_size_check = Instant::now();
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

    /// SSH inactivity timeout from settings. `None` (the stored 0) never
    /// disconnects an idle session: the keepalive probe still detects a dead
    /// link within ~90 s, so only a positive value is a user-chosen safety net.
    pub(super) fn ssh_inactivity_timeout(&self) -> Option<std::time::Duration> {
        (self.settings.ssh_inactivity_timeout_secs > 0)
            .then(|| std::time::Duration::from_secs(self.settings.ssh_inactivity_timeout_secs))
    }

    /// A timeout preset, localized for the SSH select.
    fn ssh_timeout_label(&self, secs: u64) -> String {
        match secs {
            0 => self.tr("Never", "永不").to_string(),
            secs if secs % 3600 == 0 => format!("{} h", secs / 3600),
            secs if secs % 60 == 0 => format!("{} min", secs / 60),
            secs => format!("{secs} s"),
        }
    }

    /// The auto-save mode, localized for the select row and the theme-style
    /// menu options.
    fn auto_save_label(&self, mode: AutoSaveMode) -> &'static str {
        match mode {
            AutoSaveMode::Off => self.tr("Off", "关闭"),
            AutoSaveMode::AfterDelay => self.tr("After delay", "延迟后"),
            AutoSaveMode::OnFocusChange => self.tr("On focus change", "焦点变化时"),
            AutoSaveMode::OnWindowChange => self.tr("On window change", "窗口失焦时"),
        }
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

    /// A settings row whose whole surface toggles one option: label on the
    /// left, switch on the right. `hint` adds one short line under the label;
    /// it is the only place a setting may explain itself.
    fn settings_toggle_row(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        hint: Option<SharedString>,
        active: bool,
        option: SettingsToggle,
        cx: &Context<Self>,
    ) -> AnyElement {
        let label: SharedString = label.into();
        let height = if hint.is_some() { 52.0 } else { 40.0 };
        kit::row(
            div().id(id),
            &self.theme,
            kit::RowProps {
                height,
                padding_left: 10.0,
                padding_right: 12.0,
                ..kit::RowProps::list()
            },
        )
        .gap_3()
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.toggle_settings_option(option, cx);
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgba(self.theme.text_secondary))
                        .child(label),
                )
                .when_some(hint, |this, hint| {
                    this.child(
                        div()
                            .whitespace_normal()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(hint),
                    )
                }),
        )
        .child(kit::toggle(div(), &self.theme, active))
        .into_any_element()
    }

    /// A settings select: the shared field chrome with a chevron, plus its menu
    /// below it. The app stores one open dropdown at a time, so opening this
    /// one closes any other.
    fn settings_select(
        &self,
        id: &'static str,
        kind: SettingsDropdown,
        width: f32,
        leading: Option<AnyElement>,
        label: AnyElement,
        options: Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let open = self.settings_dropdown == Some(kind);
        div()
            .relative()
            .w(px(width))
            .child(
                kit::field_trigger(div().id(id).w_full(), theme, open)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        // Opening the theme list is the reload point: a file
                        // added while Settings stayed open shows up without a
                        // separate Reload button.
                        if kind == SettingsDropdown::Theme && this.settings_dropdown != Some(kind) {
                            this.refresh_themes(cx);
                        }
                        this.settings_dropdown =
                            (this.settings_dropdown != Some(kind)).then_some(kind);
                        cx.notify();
                    }))
                    .children(leading)
                    .child(label)
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme.muted))
                            .child(if open { "▴" } else { "▾" }),
                    ),
            )
            .when(open, |this| {
                let menu = kit::menu_surface(theme)
                    .id(SharedString::from(format!("{id}-menu")))
                    .absolute()
                    .top(px(36.0))
                    .right_0()
                    .w(px(width))
                    .max_h(px(280.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(options);
                this.child(deferred(crate::ui::motion::fade_in(
                    menu,
                    "settings-menu-enter",
                    self.enter_animation(),
                )))
            })
            .into_any_element()
    }

    /// One option in a settings select. Picking it applies the change and
    /// closes the menu; the check mark and tint show the current value.
    fn settings_menu_option(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        selected: bool,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let label: SharedString = label.into();
        let id: SharedString = id.into();
        kit::row(
            div().id(id),
            &self.theme,
            kit::RowProps {
                height: 30.0,
                padding_left: 8.0,
                padding_right: 8.0,
                ..kit::RowProps::list().selected(selected)
            },
        )
        .gap_2()
        .on_click(cx.listener(move |this, _event, _window, cx| {
            on_click(this, cx);
            this.settings_dropdown = None;
            cx.notify();
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_xs()
                .text_color(rgba(if selected {
                    self.theme.accent
                } else {
                    self.theme.text_secondary
                }))
                .child(label),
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
            SettingsToggle::WindowMaterial => {
                // The appearance itself is pushed from `render`; this only
                // records the user's choice.
                self.settings.window_material = !self.settings.window_material;
                // Panes are only frosted while the window material is on, so a
                // change here can add or remove their translucent surface.
                self.apply_terminal_style(cx);
            }
            SettingsToggle::FrostedPanes => {
                self.settings.frosted_panes = !self.settings.frosted_panes;
                self.apply_terminal_style(cx);
            }
        }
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
        self.settings_dropdown = None;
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
        self.settings_dropdown = None;
        cx.notify();
    }

    pub(super) fn select_theme(&mut self, value: ThemeId, cx: &mut Context<Self>) {
        self.settings.theme = value;
        self.settings_dropdown = None;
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
            kit::RowProps {
                height: 30.0,
                padding_left: 8.0,
                padding_right: 8.0,
                ..kit::RowProps::list()
            },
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
                .min_w(px(0.0))
                .overflow_hidden()
                .text_xs()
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
        let tab = |label: &'static str, value: SettingsTab| {
            kit::section_tab(
                div().id(SharedString::from(format!("settings-tab-{label}"))),
                &self.theme,
                active == value,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.settings_tab = value;
                this.settings_dropdown = None;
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
            SettingsTab::General => self.settings_general(cx),
            SettingsTab::Agents => self.settings_agents(cx),
            SettingsTab::Shortcuts => self.settings_shortcuts(cx),
            SettingsTab::About => self.settings_about(),
        };

        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(
                div()
                    .w(px(640.0))
                    .max_h(px(640.0))
                    .overflow_hidden()
                    .rounded_lg()
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_5()
                            .pt_4()
                            .pb_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(self.tr("Settings", "设置")),
                            )
                            .child(
                                kit::icon_button(
                                    div()
                                        .id("settings-close")
                                        .size(px(26.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(self.theme.metrics().radius_sm))
                                        .text_lg()
                                        .text_color(rgba(self.theme.muted)),
                                    &self.theme,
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
                            .items_center()
                            .gap_1()
                            .px_4()
                            .pb_1()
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
                            .px_5()
                            .pt_2()
                            .pb_5()
                            .child(body),
                    ),
                self.enter_animation(),
            ))
            .into_any_element()
    }

    /// General settings, grouped into three sections in one column: labels are
    /// left-aligned and every control sits on the same right edge.
    fn settings_general(&self, cx: &Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(self.settings_appearance(cx))
            .child(self.settings_editor_section(cx))
            .child(self.settings_ssh_section(cx))
            .into_any_element()
    }

    fn settings_appearance(&self, cx: &Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let language = self.settings.language;
        let font_size = self.settings.font_size;

        let language_row = settings_row(
            theme,
            self.tr("Language", "语言"),
            None,
            div()
                .flex()
                .gap_1()
                .child(seg_button(
                    theme,
                    "English".to_string(),
                    language == Language::En,
                    cx.listener(|this, _event, _window, cx| {
                        this.settings.language = Language::En;
                        this.settings_dropdown = None;
                        this.sync_ssh_secret_tooltip(cx);
                        this.save_settings();
                        cx.notify();
                    }),
                ))
                .child(seg_button(
                    theme,
                    "中文".to_string(),
                    language == Language::Zh,
                    cx.listener(|this, _event, _window, cx| {
                        this.settings.language = Language::Zh;
                        this.settings_dropdown = None;
                        this.sync_ssh_secret_tooltip(cx);
                        this.save_settings();
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        );

        let (theme_errors, theme_warnings) = crate::theme::diagnostics();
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
        // One line per diagnostic, with the file path the parser saw. The list
        // is only built while the details are open.
        let details_open = self.theme_details_open;
        let diagnostics: Vec<String> = theme_errors
            .iter()
            .map(|error| format!("error · {}: {}", error.path, error.message))
            .chain(
                theme_warnings
                    .iter()
                    .map(|warning| format!("warning · {}: {}", warning.path, warning.message)),
            )
            .collect();
        let diagnostics_copy = diagnostics.join("\n");
        // One flat list: every theme is a file in the same folder, so there is
        // nothing to group and no "user theme" second class.
        let catalog = crate::theme::catalog();
        let mut options = Vec::new();
        for theme_data in catalog.iter() {
            options.push(self.theme_option_row(theme_data, cx));
        }
        if options.is_empty() {
            options.push(
                div()
                    .px_2()
                    .py_1()
                    .whitespace_normal()
                    .text_xs()
                    .text_color(rgba(theme.muted))
                    .child(self.tr(
                        "No themes found in the theme folder.",
                        "主题目录里没有可用的主题。",
                    ))
                    .into_any_element(),
            );
        }
        // The folder action lives where it is used: at the bottom of the theme
        // list. The examples are already in the folder, so copying one is the
        // whole customisation workflow.
        if let Some(dir) = crate::theme::directory() {
            options.push(
                div()
                    .mt_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(rgba(theme.border_soft))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        kit::text_action(
                            div().id("open-themes-folder").px_2().py_1().text_xs(),
                            theme,
                            kit::ActionTone::Muted,
                        )
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.settings_dropdown = None;
                            // The folder may not exist yet on a fresh profile;
                            // create it so the file manager opens somewhere.
                            if let Err(error) = std::fs::create_dir_all(&dir) {
                                log::warn!("create themes dir {}: {error}", dir.display());
                            }
                            if let Err(error) = crate::platform::open_directory(&dir) {
                                log::warn!("open themes dir {}: {error}", dir.display());
                            }
                            cx.notify();
                        }))
                        .child(self.tr("Open themes folder", "打开主题目录")),
                    )
                    .child(
                        div()
                            .px_2()
                            .pb_1()
                            .whitespace_normal()
                            .text_xs()
                            .text_color(rgba(theme.faint))
                            .child(self.tr(
                                "Edit or copy a .toml file; reopening this list applies it.",
                                "编辑或复制 .toml 文件，重新打开此列表后生效。",
                            )),
                    )
                    .into_any_element(),
            );
        }

        let current_name = theme.data.name.clone();
        let current_accent = theme.accent;
        let theme_label = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .text_sm()
            .text_color(rgba(theme.text))
            .child(current_name)
            .into_any_element();
        let theme_row = settings_row(
            theme,
            self.tr("Theme", "主题"),
            None,
            self.settings_select(
                "theme-select",
                SettingsDropdown::Theme,
                260.0,
                Some(
                    div()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(rgba(current_accent))
                        .into_any_element(),
                ),
                theme_label,
                options,
                cx,
            ),
        );

        let font_size_row = settings_row(
            theme,
            self.tr("Font size", "字号"),
            None,
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .rounded(px(theme.metrics().radius_sm))
                        .border(px(theme.metrics().border_width))
                        .border_color(rgba(theme.border_strong))
                        .bg(rgba(theme.input_bg))
                        .child(stepper_button(
                            theme,
                            "font-smaller",
                            "−",
                            cx.listener(|this, _event, _window, cx| {
                                this.settings.font_size = (this.settings.font_size - 1.0).max(10.0);
                                this.apply_font_size(cx);
                                this.save_settings();
                                cx.notify();
                            }),
                        ))
                        .child(
                            div()
                                .w(px(56.0))
                                .text_center()
                                .text_xs()
                                .text_color(rgba(theme.text))
                                .child(format!("{font_size:.0} px")),
                        )
                        .child(stepper_button(
                            theme,
                            "font-larger",
                            "+",
                            cx.listener(|this, _event, _window, cx| {
                                this.settings.font_size = (this.settings.font_size + 1.0).min(22.0);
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
                        .text_color(rgba(theme.text_secondary))
                        .child(format!("Aa {}", cob_brand::NAME)),
                )
                .into_any_element(),
        );

        // The theme decides the terminal font. When the requested family is
        // not installed the bundled one is used, and this hint is the only
        // place that says so.
        let font_hint = self.theme_font_missing.as_ref().map(|requested| {
            (
                SharedString::from(format!(
                    "{} \"{}\" — {} {}",
                    self.tr("theme font", "主题字体"),
                    requested,
                    self.tr("not installed, using", "未安装，已回退到"),
                    self.terminal_font
                )),
                theme.warn,
            )
        });
        let font_row = settings_row(
            theme,
            self.tr("Font", "字体"),
            font_hint,
            div()
                .max_w(px(260.0))
                .overflow_hidden()
                .truncate()
                .text_xs()
                .text_color(rgba(theme.muted))
                .child(self.terminal_font.clone())
                .into_any_element(),
        );

        let window_row = self.settings_toggle_row(
            "window-material",
            self.tr("Frosted window", "毛玻璃窗口"),
            None,
            self.settings.window_material,
            SettingsToggle::WindowMaterial,
            cx,
        );
        let panes_row = self.settings_toggle_row(
            "frosted-panes",
            self.tr("Frosted content", "毛玻璃内容区"),
            Some(SharedString::from(
                self.tr("Needs Frosted window.", "需先开启毛玻璃窗口。"),
            )),
            self.settings.frosted_panes,
            SettingsToggle::FrostedPanes,
            cx,
        );

        let mut rows = vec![language_row, theme_row];
        if let Some(problem) = theme_problem {
            rows.push(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .whitespace_normal()
                            .text_xs()
                            .text_color(rgba(theme.warn))
                            .child(problem),
                    )
                    .child(
                        kit::button(
                            div().id("theme-details-toggle"),
                            theme,
                            kit::ButtonKind::Ghost,
                            kit::ButtonSize::Compact,
                        )
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.theme_details_open = !this.theme_details_open;
                            cx.notify();
                        }))
                        .child(if details_open {
                            self.tr("Hide details", "收起详情")
                        } else {
                            self.tr("Details", "详情")
                        }),
                    )
                    .into_any_element(),
            );
            if details_open {
                rows.push(
                    div()
                        .px_3()
                        .pb_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div().flex().justify_end().child(
                                kit::button(
                                    div().id("theme-details-copy"),
                                    theme,
                                    kit::ButtonKind::Ghost,
                                    kit::ButtonSize::Compact,
                                )
                                .on_click(cx.listener(move |_this, _event, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        diagnostics_copy.clone(),
                                    ));
                                }))
                                .child(self.tr("Copy", "复制")),
                            ),
                        )
                        .child(
                            div()
                                .id("theme-details")
                                .max_h(px(140.0))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .children(diagnostics.iter().map(|line| {
                                    div()
                                        .whitespace_normal()
                                        .text_xs()
                                        .text_color(rgba(theme.muted))
                                        .child(line.clone())
                                })),
                        )
                        .into_any_element(),
                );
            }
        }
        rows.push(font_size_row);
        rows.push(font_row);
        rows.push(window_row);
        rows.push(panes_row);

        settings_section(theme, self.tr("APPEARANCE", "外观"), None, rows)
    }

    fn settings_editor_section(&self, cx: &Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let auto_save = self.settings.editor.auto_save;
        let auto_save_options = [
            (AutoSaveMode::Off, "auto-save-off", "Off", "关闭"),
            (
                AutoSaveMode::AfterDelay,
                "auto-save-delay",
                "After delay",
                "延迟后",
            ),
            (
                AutoSaveMode::OnFocusChange,
                "auto-save-focus",
                "On focus change",
                "焦点变化时",
            ),
            (
                AutoSaveMode::OnWindowChange,
                "auto-save-window",
                "On window change",
                "窗口失焦时",
            ),
        ]
        .into_iter()
        .map(|(mode, id, en, zh)| {
            self.settings_menu_option(
                id,
                self.tr(en, zh),
                auto_save == mode,
                cx,
                move |this, cx| {
                    this.settings.editor.auto_save = mode;
                    this.save_settings();
                    cx.notify();
                },
            )
        })
        .collect::<Vec<_>>();
        let auto_save_row = settings_row(
            theme,
            self.tr("Auto save", "自动保存"),
            None,
            self.settings_select(
                "setting-auto-save",
                SettingsDropdown::AutoSave,
                200.0,
                None,
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(rgba(theme.text))
                    .child(self.auto_save_label(auto_save))
                    .into_any_element(),
                auto_save_options,
                cx,
            ),
        );
        let rows = vec![
            auto_save_row,
            self.settings_toggle_row(
                "setting-confirm-delete",
                self.tr("Confirm before delete", "删除前确认"),
                None,
                self.settings.explorer.confirm_delete,
                SettingsToggle::ConfirmDelete,
                cx,
            ),
            self.settings_toggle_row(
                "setting-auto-reveal",
                self.tr("Reveal active file", "自动定位当前文件"),
                None,
                self.settings.explorer.auto_reveal,
                SettingsToggle::AutoReveal,
                cx,
            ),
            self.settings_toggle_row(
                "setting-preview-tabs",
                self.tr("Preview tabs on single click", "单击打开预览标签"),
                None,
                self.settings.editor.preview_tabs,
                SettingsToggle::PreviewTabs,
                cx,
            ),
            self.settings_toggle_row(
                "setting-use-gitignore",
                self.tr("Search respects .gitignore", "搜索使用 .gitignore"),
                None,
                self.settings.search.use_gitignore,
                SettingsToggle::UseGitignore,
                cx,
            ),
        ];
        let restore = kit::text_action(
            div().id("restore-editor-scm").text_xs(),
            theme,
            kit::ActionTone::Muted,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.request_settings_reset(SettingsReset::EditorScm, cx);
        }))
        .child(self.tr("Restore defaults", "恢复默认"))
        .into_any_element();
        settings_section(
            theme,
            self.tr("EDITOR & FILES", "编辑器与文件"),
            Some(restore),
            rows,
        )
    }

    fn settings_ssh_section(&self, cx: &Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let current = self.settings.ssh_inactivity_timeout_secs;
        let timeout_options = SSH_IDLE_TIMEOUT_PRESETS
            .into_iter()
            .map(|secs| {
                self.settings_menu_option(
                    format!("ssh-timeout-{secs}"),
                    self.ssh_timeout_label(secs),
                    current == secs,
                    cx,
                    move |this, cx| {
                        this.settings.ssh_inactivity_timeout_secs = secs;
                        this.save_settings();
                        cx.notify();
                    },
                )
            })
            .collect::<Vec<_>>();
        let row = settings_row(
            theme,
            self.tr("Idle timeout", "空闲超时"),
            Some((
                SharedString::from(self.tr(
                    "0 means never; the keepalive probe still detects dead links.",
                    "0 表示永不断开；保活探测仍能发现死链。",
                )),
                theme.muted,
            )),
            self.settings_select(
                "setting-ssh-idle-timeout",
                SettingsDropdown::SshIdleTimeout,
                200.0,
                None,
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(rgba(theme.text))
                    .child(self.ssh_timeout_label(current))
                    .into_any_element(),
                timeout_options,
                cx,
            ),
        );
        settings_section(theme, self.tr("SSH", "SSH"), None, vec![row])
    }

    fn settings_agents(&self, cx: &Context<Self>) -> AnyElement {
        let theme = &self.theme;
        // A remote window monitors the SSH host, a local window the machine
        // running CobDeck. Show the list the active scan fills instead of the
        // (empty) local list in remote windows.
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
        let zh = matches!(self.settings.language, Language::Zh);
        let mut rows = Vec::new();
        for view in views {
            let definition = &view.agent.definition;
            let id = definition.id.clone();
            // A saved definition can also carry `enabled: false`; both flags
            // have to agree or the row could never be turned back on.
            let disabled = self.settings.disabled(&id) || !definition.enabled;
            let installed = view.installed;
            let enabled = installed && !disabled;
            let status = if installed {
                view.version
                    .clone()
                    .unwrap_or_else(|| self.tr("installed", "已安装").to_string())
            } else {
                self.tr("not installed", "未安装").to_string()
            };
            rows.push(
                kit::row(
                    div().id(SharedString::from(format!("setting-agent-{id}"))),
                    theme,
                    kit::RowProps {
                        height: 40.0,
                        padding_left: 10.0,
                        padding_right: 12.0,
                        ..kit::RowProps::list()
                    },
                )
                .gap_3()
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
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_sm()
                        .text_color(rgba(if installed { theme.text } else { theme.dim }))
                        .child(definition.localized_name(zh).to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(if installed { theme.muted } else { theme.dim }))
                        .child(status),
                )
                .child(kit::toggle(div(), theme, enabled))
                .into_any_element(),
            );
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .px_3()
                    .py_3()
                    .text_xs()
                    .text_color(rgba(theme.muted))
                    .child(self.tr("No agents discovered.", "没有发现 Agent。"))
                    .into_any_element(),
            );
        }
        let refresh = kit::button(
            div().id("refresh-agents"),
            theme,
            kit::ButtonKind::Secondary,
            kit::ButtonSize::Compact,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.rescan_agents(cx);
        }))
        .child(self.tr("Refresh", "刷新"))
        .into_any_element();
        let caption = if remote {
            self.tr("AGENTS ON THIS HOST", "此主机上的 AGENT")
        } else {
            self.tr("AGENTS ON THIS MACHINE", "本机 AGENT")
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(settings_section(theme, caption, Some(refresh), rows))
            .when(scanning, |this| {
                this.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(rgba(theme.muted))
                        .child(self.tr("Scanning installed agents…", "正在扫描已安装的 Agent…")),
                )
            })
            .child(
                kit::text_action(
                    div().id("add-custom-agent").text_xs(),
                    theme,
                    kit::ActionTone::Accent,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.settings_dropdown = None;
                    this.open_custom_agent(window, cx);
                }))
                .child(self.tr("+ Register custom agent", "+ 注册自定义 Agent")),
            )
            .into_any_element()
    }

    fn settings_shortcuts(&self, cx: &Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let mut rows = Vec::new();
        let shortcuts = self.settings.shortcuts.clone();
        // A settings map is sorted by action id, which puts "palette" between
        // "next_tab" and "prev_tab". Group related actions instead so the list
        // reads as a tool the user can scan.
        let mut entries: Vec<(&String, &String)> = self.settings.shortcuts.iter().collect();
        entries.sort_by_key(|(action, _)| {
            (
                shortcut_rank(action.as_str()),
                self.shortcut_label(action.as_str()).to_lowercase(),
            )
        });
        for (key, value) in entries {
            let action = key.clone();
            let recording = self.recording_shortcut.as_deref() == Some(key.as_str());
            // Prefix chords ("Ctrl+B c") contain a space and cannot collide
            // with a single keystroke; two single chords that are equal would
            // silently shadow each other.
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
                    theme,
                    kit::RowProps {
                        height: 38.0,
                        padding_left: 10.0,
                        padding_right: 12.0,
                        ..kit::RowProps::list()
                    },
                )
                .gap_3()
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.recording_shortcut = Some(action.clone());
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .text_color(rgba(theme.text_secondary))
                        .child(self.shortcut_label(key)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(if recording || conflict {
                            theme.warn
                        } else {
                            theme.accent
                        }))
                        .child(if recording {
                            self.tr("press keys…", "按下快捷键…").to_string()
                        } else if conflict {
                            format!("{value} (!)")
                        } else {
                            value.clone()
                        }),
                )
                .into_any_element(),
            );
        }
        let restore = kit::text_action(
            div().id("restore-shortcuts").text_xs(),
            theme,
            kit::ActionTone::Muted,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.request_settings_reset(SettingsReset::Shortcuts, cx);
        }))
        .child(self.tr("Restore defaults", "恢复默认"))
        .into_any_element();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(settings_section(
                theme,
                self.tr("KEYBOARD SHORTCUTS", "键盘快捷键"),
                Some(restore),
                rows,
            ))
            .child(
                div()
                    .px_1()
                    .whitespace_normal()
                    .text_xs()
                    .text_color(rgba(theme.faint))
                    .child(self.tr(
                        "Click a shortcut and press the new keys. Esc cancels.",
                        "点击快捷键后按下新的组合键；Esc 取消。",
                    )),
            )
            .into_any_element()
    }

    fn settings_about(&self) -> AnyElement {
        let theme = &self.theme;
        let value = |text: String| {
            div()
                .max_w(px(360.0))
                .overflow_hidden()
                .truncate()
                .text_xs()
                .text_color(rgba(theme.muted))
                .child(text)
                .into_any_element()
        };
        let rows = vec![
            settings_row(
                theme,
                self.tr("Version", "版本"),
                None,
                value(format!("{} {}", cob_brand::NAME, cob_brand::VERSION)),
            ),
            settings_row(
                theme,
                self.tr("Built with", "技术栈"),
                None,
                value("Rust 2024 · GPUI · alacritty_terminal · russh".to_string()),
            ),
            settings_row(
                theme,
                self.tr("Theme", "主题"),
                None,
                value(self.theme.data.name.clone()),
            ),
            settings_row(
                theme,
                self.tr("State", "状态文件"),
                None,
                value(self.state_path.display().to_string()),
            ),
            settings_row(
                theme,
                self.tr("Settings", "设置文件"),
                None,
                value(self.settings_path.display().to_string()),
            ),
        ];
        settings_section(theme, self.tr("ABOUT", "关于"), None, rows)
    }

    /// Human label for a shortcut action id, so the list reads as actions
    /// instead of raw settings keys.
    fn shortcut_label(&self, action: &str) -> String {
        match action {
            "palette" => self.tr("Command palette", "命令面板"),
            "quick_open" => self.tr("Quick open", "快速打开"),
            "toggle_sidebar" => self.tr("Toggle sidebar", "切换侧边栏"),
            "toggle_dock" => self.tr("Toggle dock", "切换右侧面板"),
            "save" => self.tr("Save file", "保存文件"),
            "split_right" => self.tr("Split right", "向右分屏"),
            "split_down" => self.tr("Split down", "向下分屏"),
            "close_pane" => self.tr("Close pane", "关闭窗格"),
            "new_tab" => self.tr("New tab", "新建标签"),
            "next_tab" => self.tr("Next tab", "下一个标签"),
            "prev_tab" => self.tr("Previous tab", "上一个标签"),
            "focus_pane" => self.tr("Focus pane", "聚焦窗格"),
            "go_back" => self.tr("Go back", "后退"),
            "go_forward" => self.tr("Go forward", "前进"),
            "markdown_preview" => self.tr("Markdown preview", "Markdown 预览"),
            "find" => self.tr("Find", "查找"),
            "replace" => self.tr("Replace", "替换"),
            "new_window" => self.tr("New window", "新建窗口"),
            other => other,
        }
        .to_string()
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
                    "Restore editor & file defaults?",
                    "恢复编辑器与文件默认设置？",
                ),
                self.tr(
                    "Auto save, delete confirmation, reveal, preview tabs and .gitignore filtering return to their defaults. Hidden editor and SCM values reset too.",
                    "自动保存、删除确认、自动定位、预览标签与搜索 .gitignore 恢复默认，未开放的编辑器与 Git 选项也一并重置。",
                ),
            ),
            SettingsReset::Shortcuts => (
                self.tr("Restore default shortcuts?", "恢复默认快捷键？"),
                self.tr(
                    "All shortcuts return to their default keys; custom bindings are lost.",
                    "所有快捷键恢复默认组合键，自定义绑定会丢失。",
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

/// A settings section: a quiet caption, an optional trailing action and the
/// card that holds the rows. Every tab uses this skeleton, so switching tabs
/// cannot change the card chrome.
fn settings_section(
    theme: &theme::ThemeSnapshot,
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    rows: Vec<AnyElement>,
) -> AnyElement {
    let title: SharedString = title.into();
    let mut header = div().flex().items_center().gap_2().px_1().child(
        div()
            .flex_1()
            .text_xs()
            .text_color(rgba(theme.faint))
            .child(title),
    );
    if let Some(trailing) = trailing {
        header = header.child(trailing);
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(header)
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(theme.metrics().radius_md))
                .border(px(theme.metrics().border_width))
                .border_color(rgba(theme.border_soft))
                .bg(rgba(theme.panel_alt))
                .p_1()
                .children(rows),
        )
        .into_any_element()
}

/// Group order for the shortcut list: navigation, editing, tabs, panes,
/// layout and windows. Unknown actions sort last.
fn shortcut_rank(action: &str) -> u8 {
    match action {
        "palette" | "quick_open" => 0,
        "save" => 1,
        "find" | "replace" | "markdown_preview" => 2,
        "go_back" | "go_forward" => 3,
        "new_tab" | "next_tab" | "prev_tab" => 4,
        "split_right" | "split_down" | "close_pane" | "focus_pane" => 5,
        "toggle_sidebar" | "toggle_dock" => 6,
        "new_window" => 7,
        _ => 9,
    }
}

/// One static settings row: the label (and an optional hint line) on the left,
/// the control on the right. Interactive rows use `kit::row` for their hover.
fn settings_row(
    theme: &theme::ThemeSnapshot,
    label: impl Into<SharedString>,
    hint: Option<(SharedString, u32)>,
    control: AnyElement,
) -> AnyElement {
    let label: SharedString = label.into();
    div()
        .min_h(px(40.0))
        .px_3()
        .py_2()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgba(theme.text_secondary))
                        .child(label),
                )
                .when_some(hint, |this, (hint, color)| {
                    this.child(
                        div()
                            .whitespace_normal()
                            .text_xs()
                            .text_color(rgba(color))
                            .child(hint),
                    )
                }),
        )
        .child(control)
        .into_any_element()
}
