//! Settings: persistence, theme, toggles, and the settings modal.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;
use gpui_kit::component::ActiveTheme as _;

/// Idle-timeout presets offered by the Settings row, in seconds. `0` is
/// "never": the 30 s keepalive probe still detects a dead link, so a silent
/// but healthy connection survives indefinitely.
const SSH_IDLE_TIMEOUT_PRESETS: [u64; 5] = [0, 30 * 60, 60 * 60, 4 * 60 * 60, 24 * 60 * 60];

/// The one control column: every select, the font stepper and the font value
/// fill or right-align to this width, so the rows read as a grid instead of
/// a ragged right edge with controls of arbitrary length.
const CONTROL_WIDTH: f32 = 220.0;

impl CobDeckApp {
    /// The terminal style the current theme and settings ask for.
    pub(super) fn terminal_style(&self, cx: &gpui::App) -> TerminalStyle {
        let mut style = TerminalStyle::from_gpui_kit(
            cx.theme(),
            self.theme.terminal(),
            self.theme.selection(),
            kit_selection(self.settings.terminal_selection),
            kit_right_click(self.settings.terminal_right_click),
            kit_middle_click(self.settings.terminal_middle_click),
        )
        .with_font_family(self.terminal_font.clone())
        .with_font_size(self.settings.font_size)
        .with_padding(self.theme.metrics().terminal_padding);
        style.frosted_panes = self.pane_surface().is_some();
        // Without the frosted surface the pane well is the opaque window
        // background, so the terminal knows exactly what is behind it.
        style.behind = (!style.frosted_panes).then_some(self.theme.bg);
        // A frosted pane separates the selection from the desktop behind it;
        // an opaque pane (or a window that only shows clear glass) does not, so
        // the fill is strengthened there.
        style.selection_bg = self
            .theme
            .selection_fill(style.frosted_panes && self.settings.window_blur);
        style
    }

    pub(super) fn apply_font_size(&mut self, cx: &mut Context<Self>) {
        self.apply_terminal_style(cx);
    }

    /// Push the current style to every pane, including stashed workspaces.
    pub(super) fn apply_terminal_style(&mut self, cx: &mut Context<Self>) {
        let style = self.terminal_style(cx);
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
        // Background hosts keep live sessions; their panes must follow a
        // theme/font change too, not only when they are switched back in.
        for slot in self.hosts.values() {
            for space in slot.state.spaces.values() {
                for pane in space.panes.values() {
                    pane.view
                        .update(cx, |view, cx| view.apply_style(style.clone(), cx));
                }
            }
        }
    }

    /// Resolve the code and UI font choices against the text system.
    fn resolve_fonts(&mut self, cx: &Context<Self>) {
        let (code_font, code_missing) =
            crate::fonts::resolve_code_font(&self.settings.code_font, &self.theme, cx);
        let (ui_font, ui_missing) = crate::fonts::resolve_ui_font(&self.settings.ui_font, cx);
        self.terminal_font = code_font;
        self.code_font_missing = code_missing;
        self.ui_font = ui_font;
        self.ui_font_missing = ui_missing;
    }

    fn refresh_font_catalog(&mut self, cx: &Context<Self>) {
        self.font_catalog = crate::fonts::available_families(cx);
    }

    fn apply_font_setting(&mut self, choice: FontChoice, ui: bool, cx: &mut Context<Self>) {
        if ui {
            self.settings.ui_font = choice;
        } else {
            self.settings.code_font = choice;
        }
        self.resolve_fonts(cx);
        self.apply_terminal_style(cx);
        self.save_settings();
        cx.notify();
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
            if self.workspace_remote().is_some() {
                self.reload_tree(cx);
                self.refresh_remote_git(cx);
            } else if self.settings.scm.auto_refresh {
                self.refresh_git_async(cx);
            }
        }
        self.last_window_active = active;
    }

    pub(super) fn remember_window_size(&mut self, window: &Window) {
        // New windows open at the fixed default size; only the window restored
        // at startup records a size for the next startup.
        if !self.primary_window {
            return;
        }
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
        let focus = name.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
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
        let sidebar = self.sidebar_layout_width();
        let dock = DOCK_RAIL_WIDTH
            + if self.show_dock {
                self.settings.dock_width + SPLITTER_WIDTH
            } else {
                0.0
            };
        (viewport_width - sidebar - dock - SPLITTER_WIDTH - MIN_TERMINAL_WIDTH).clamp(320.0, 1200.0)
    }

    /// Sidebar footprint including its resize seam when expanded. A collapsed
    /// sidebar keeps the same width as the right FILES/SEARCH/GIT rail.
    pub(super) fn sidebar_layout_width(&self) -> f32 {
        if self.sidebar_open {
            self.settings.sidebar_width + SPLITTER_WIDTH
        } else {
            DOCK_RAIL_WIDTH
        }
    }

    pub(super) fn editor_panel_width(&self, viewport_width: f32) -> f32 {
        self.settings
            .editor_width
            .clamp(320.0, self.editor_width_max(viewport_width))
    }

    pub(super) fn dock_width_max(&self, viewport_width: f32) -> f32 {
        let sidebar = self.sidebar_layout_width();
        let editor = if self.editors.is_empty() || self.settings.editor_mode == EditorMode::Drawer {
            0.0
        } else {
            self.settings.editor_width.clamp(320.0, 1200.0)
        };
        (viewport_width
            - sidebar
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
    /// left, switch on the right. `disabled` greys the row out and removes its
    /// click handler (for a switch that depends on another one).
    fn settings_toggle_row(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        disabled: bool,
        active: bool,
        option: SettingsToggle,
        cx: &Context<Self>,
    ) -> AnyElement {
        let label: SharedString = label.into();
        let row = kit::row(
            div().id(id),
            &self.theme,
            kit::RowProps {
                height: 40.0,
                padding_left: 10.0,
                padding_right: 12.0,
                state: if disabled {
                    kit::RowState::Disabled
                } else {
                    kit::RowState::Normal
                },
                ..kit::RowProps::list()
            },
        )
        .gap_3();
        let row = if disabled {
            row
        } else {
            row.on_click(cx.listener(move |this, _event, _window, cx| {
                this.toggle_settings_option(option, cx);
            }))
        };
        let label_color = if disabled {
            self.theme.disabled
        } else {
            self.theme.text_secondary
        };
        let switch = if disabled {
            kit::toggle_disabled(div(), &self.theme, active)
        } else {
            kit::toggle(div(), &self.theme, active)
        };
        row.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(rgba(label_color))
                        .child(label),
                ),
        )
        .child(switch)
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
        label: impl Into<SharedString>,
        options: Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.settings_select_with_header(id, kind, width, label, None, None, options, cx)
    }

    /// A settings select with an optional leading preview and a control pinned
    /// above its scrolling options. Every trigger gets the same centred label
    /// slot and right-aligned chevron here, so individual rows cannot drift.
    fn settings_select_with_header(
        &self,
        id: &'static str,
        kind: SettingsDropdown,
        width: f32,
        label: impl Into<SharedString>,
        leading: Option<AnyElement>,
        header: Option<AnyElement>,
        options: Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let label: SharedString = label.into();
        let open = self.settings_dropdown == Some(kind);
        // A narrow trigger may sit next to another control (the theme folder
        // button), so the menu keeps a readable minimum width and grows left.
        div()
            .relative()
            .w(px(width))
            .child(
                kit::select_trigger(id, theme, open, label, leading).on_click(cx.listener(
                    move |this, _event, window, cx| {
                        let opening = this.settings_dropdown != Some(kind);
                        // Opening the theme list is the reload point: a file
                        // added while Settings stayed open shows up without a
                        // separate Reload button.
                        if kind == SettingsDropdown::Theme && opening {
                            this.refresh_themes(cx);
                        }
                        if opening
                            && matches!(kind, SettingsDropdown::CodeFont | SettingsDropdown::UiFont)
                        {
                            this.refresh_font_catalog(cx);
                            this.font_search_query.clear();
                            this.font_search.update(cx, |field, cx| {
                                field.set_value("", cx);
                                window.focus(field.focus_handle(), cx);
                            });
                        }
                        this.settings_dropdown = opening.then_some(kind);
                        cx.notify();
                    },
                )),
            )
            .when(open, |this| {
                this.child(kit::select_menu(
                    id,
                    theme,
                    Some(width),
                    header,
                    options,
                    self.enter_animation(),
                ))
            })
            .into_any_element()
    }

    /// One option in a settings select. Picking it applies the change and
    /// closes the menu; the accent tint marks the current value.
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
        // A long font family name truncates at the menu width, so it gets a
        // tooltip with the full name. Short labels (language, theme, methods)
        // would only echo themselves.
        let wide = label
            .chars()
            .map(|ch| if ch.is_ascii() { 1 } else { 2 })
            .sum::<usize>()
            > 24;
        let mut option = kit::SelectOption::new(label.clone(), selected);
        if wide {
            option = option.tooltip(label);
        }
        kit::select_option(id, &self.theme, option)
            .on_click(cx.listener(move |this, _event, _window, cx| {
                on_click(this, cx);
                this.settings_dropdown = None;
                cx.notify();
            }))
            .into_any_element()
    }

    pub(super) fn toggle_settings_option(
        &mut self,
        option: SettingsToggle,
        cx: &mut Context<Self>,
    ) {
        // A platform that cannot show the backdrop has these rows disabled; a
        // stale click (focus still on the row when the window changed) must
        // not record an inert preference.
        let material_supported = crate::backdrop::material_support();
        match option {
            SettingsToggle::WindowMaterial => {
                if material_supported {
                    // The appearance itself is pushed from `render`; this only
                    // records the user's choice.
                    self.settings.window_material = !self.settings.window_material;
                    // Panes are only frosted while the window material is on,
                    // so a change here can add or remove their translucent
                    // surface.
                    self.apply_terminal_style(cx);
                }
            }
            SettingsToggle::WindowBlur => {
                // A machine that cannot show the material has no use for the
                // blur switch either, so a stale click must not record it.
                if self.settings.window_material && material_supported {
                    self.settings.window_blur = !self.settings.window_blur;
                    // Clear glass changes how the selection reads against the
                    // pane, so the terminal style must follow immediately.
                    self.apply_terminal_style(cx);
                }
            }
            SettingsToggle::ClearAcrylic => {
                // Windows 11 only; the row is hidden elsewhere. The backdrop
                // is pushed from `render`, so only the choice is recorded. It
                // is disabled while the backdrop does not blur, so a stale
                // click must not toggle it.
                if self.settings.window_material && material_supported && self.settings.window_blur
                {
                    self.settings.clear_acrylic = !self.settings.clear_acrylic;
                }
            }
            SettingsToggle::FrostedPanes => {
                // The row is disabled while the window material is off or the
                // machine cannot show it, so a stale click must not flip an
                // inert setting.
                if self.settings.window_material && material_supported {
                    self.settings.frosted_panes = !self.settings.frosted_panes;
                    self.apply_terminal_style(cx);
                }
            }
            SettingsToggle::FrostedEditor => {
                // The editor surface reads this independently of terminal
                // panes and repaints on the settings notification.
                if self.settings.window_material && material_supported {
                    self.settings.frosted_editor = !self.settings.frosted_editor;
                }
            }
            SettingsToggle::MultiHostWindow => {
                self.settings.multi_host_window = !self.settings.multi_host_window;
            }
            SettingsToggle::NavigationArrows => {
                self.settings.navigation_enabled = !self.settings.navigation_enabled;
            }
            SettingsToggle::EditorDrawer => {
                self.settings.editor_mode = match self.settings.editor_mode {
                    EditorMode::Classic => EditorMode::Drawer,
                    EditorMode::Drawer => EditorMode::Classic,
                };
                self.reset_editor_drawer();
                if self.settings.editor_mode == EditorMode::Drawer && !self.editors.is_empty() {
                    self.reveal_editor_drawer();
                    self.focus_editor_pending = true;
                }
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
            SettingsReset::Shortcuts => self.apply_default_shortcuts(cx),
        }
        cx.notify();
    }

    fn apply_default_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.settings.shortcuts = cob_config::default_shortcuts();
        self.recording_shortcut = None;
        self.save_settings();
        cx.notify();
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings = true;
        self.settings_tab = SettingsTab::Appearance;
        self.settings_dropdown = None;
        // The recorder belongs to the settings dialog; never open with a stale
        // action still waiting for keys.
        self.recording_shortcut = None;
        // The dialog is a covering modal on a software renderer, so the pane
        // that had focus is not built while it is open. The card takes focus
        // itself, otherwise no key path exists and Esc / Ctrl+, / shortcut
        // recording are all dropped.
        window.focus(&self.settings_focus, cx);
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

    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings = false;
        self.settings_dropdown = None;
        // Closing the dialog ends shortcut recording. Leaving the recorder set
        // kept `KeyboardOwner::ShortcutRecording` alive after the dialog was
        // gone: the next Ctrl/Alt chord silently rebound a shortcut and, on a
        // software renderer, the shell was not built at all because the
        // recorder still counted as a full-window modal — the whole window
        // painted empty and looked crashed.
        self.recording_shortcut = None;
        // The card owned the focus while the dialog was open; hand it back so
        // the shell is typable again (its pane was not in the render tree).
        self.focus_active(window, cx);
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

    /// Re-derive the active snapshot from the theme's declared metrics plus the
    /// corner-radius override. One entry point for the radius setting, like
    /// `apply_theme` for the palette.
    pub(super) fn apply_corner_radius(&mut self, cx: &mut Context<Self>) {
        let snapshot = theme::set_radius_override(self.settings.corner_radius);
        self.install_theme(snapshot, cx);
    }

    fn install_theme(
        &mut self,
        snapshot: std::sync::Arc<theme::ThemeSnapshot>,
        cx: &mut Context<Self>,
    ) {
        let changed = self.theme.revision != snapshot.revision;
        self.theme = snapshot;
        // A global theme snapshot carries no glass state; keep the window's own
        // material on the newly installed theme.
        self.sync_theme_glass();
        install_kit_theme(&self.theme, &self.ui_font, &self.terminal_font, cx);
        // The Markdown preview's `TextView` reads its scrollbar and default
        // typography from the component library's own global theme; keep it in
        // step with this snapshot (after the material sets the selection fill).
        markdown::install_base_theme(&self.theme, cx);
        if changed {
            // Palette, font, inset and scrollbar width reach the panes
            // together; `TerminalView::apply_style` pushes the palette to the
            // session actor, so there is one path for a theme change.
            self.resolve_fonts(cx);
            self.apply_terminal_style(cx);
        }
        cx.notify();
    }

    /// One row of the theme dropdown. Shared by the built-in and user groups so
    /// the two lists cannot drift (id, swatch, scheme, selected tint).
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
        let option = kit::SelectOption::new(theme_data.name.clone(), selected)
            .leading(
                div()
                    .size(px(8.0))
                    .rounded_full()
                    .bg(rgba(accent))
                    .into_any_element(),
            )
            .trailing(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.faint))
                    .child(scheme)
                    .into_any_element(),
            );
        kit::select_option(
            SharedString::from(format!("theme-option-{}", theme_data.id)),
            &self.theme,
            option,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            cx.stop_propagation();
            this.select_theme(value.clone(), cx);
        }))
        .into_any_element()
    }

    pub(super) fn settings_modal(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (window_width, window_height) = logical_window_size(window);
        let modal_width = (window_width * 0.86).clamp(640.0, 880.0);
        let modal_height = (window_height * 0.84).clamp(420.0, 620.0);
        let active = self.settings_tab;
        let nav_item = |id: &'static str, label: &'static str, value: SettingsTab| {
            let selected = active == value;
            let label_color = if selected {
                self.theme.accent
            } else {
                self.theme.muted
            };
            kit::row(
                div()
                    .id(SharedString::from(format!("settings-nav-{id}")))
                    .w_full(),
                &self.theme,
                kit::RowProps {
                    height: 34.0,
                    padding_left: 10.0,
                    padding_right: 10.0,
                    text: kit::RowText::Small,
                    ..kit::RowProps::list().selected(selected)
                },
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.settings_tab = value;
                this.settings_dropdown = None;
                // A row's recorder lives only while the Shortcuts tab (and the
                // dialog) is on screen; switching tabs must not leave it
                // waiting for the next chord.
                this.recording_shortcut = None;
                if value == SettingsTab::Agents {
                    // Pick up agents installed since launch when the tab is
                    // opened; the Refresh button forces it again.
                    this.scan_agents(cx);
                }
                cx.notify();
            }))
            .child(div().text_color(rgba(label_color)).child(label))
        };

        let body = match self.settings_tab {
            SettingsTab::Appearance => self.settings_appearance(cx),
            SettingsTab::Terminal => self.settings_terminal(cx),
            SettingsTab::Editor => self.settings_editor(cx),
            SettingsTab::Remote => self.settings_remote(cx),
            SettingsTab::Agents => self.settings_agents(cx),
            SettingsTab::Shortcuts => self.settings_shortcuts(cx),
            SettingsTab::About => self.settings_about(),
        };

        let modal = kit::centered(kit::backdrop(&self.theme, true, self.enter_animation())).child(
            kit::fade_body(
                div()
                    .w(px(modal_width))
                    .h(px(modal_height))
                    .track_focus(&self.settings_focus)
                    .overflow_hidden()
                    .rounded(px(self.theme.metrics().radius_md))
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
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.close_settings(window, cx);
                                }))
                                .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .flex()
                            .border_t_1()
                            .border_color(rgba(self.theme.border_soft))
                            .child(
                                div()
                                    .w(px(204.0))
                                    .flex_none()
                                    .h_full()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .p_3()
                                    .border_r_1()
                                    .border_color(rgba(self.theme.border_soft))
                                    .bg(rgba(self.theme.panel_alt))
                                    .child(settings_nav_group(
                                        &self.theme,
                                        self.tr("Workspace", "工作区"),
                                    ))
                                    .child(nav_item(
                                        "appearance",
                                        self.tr("Appearance", "外观"),
                                        SettingsTab::Appearance,
                                    ))
                                    .child(nav_item(
                                        "terminal",
                                        self.tr("Terminal", "终端"),
                                        SettingsTab::Terminal,
                                    ))
                                    .child(nav_item(
                                        "editor",
                                        self.tr("Editor", "编辑器"),
                                        SettingsTab::Editor,
                                    ))
                                    .child(settings_nav_group(
                                        &self.theme,
                                        self.tr("Connections", "连接"),
                                    ))
                                    .child(nav_item(
                                        "remote",
                                        self.tr("Remote access", "远程访问"),
                                        SettingsTab::Remote,
                                    ))
                                    .child(settings_nav_group(
                                        &self.theme,
                                        self.tr("Tools", "工具"),
                                    ))
                                    .child(nav_item(
                                        "agents",
                                        self.tr("Agents", "Agent"),
                                        SettingsTab::Agents,
                                    ))
                                    .child(nav_item(
                                        "shortcuts",
                                        self.tr("Shortcuts", "快捷键"),
                                        SettingsTab::Shortcuts,
                                    ))
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .border_t_1()
                                            .border_color(rgba(self.theme.border_soft))
                                            .pt_2()
                                            .child(nav_item(
                                                "about",
                                                self.tr("About", "关于"),
                                                SettingsTab::About,
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-body")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h_full()
                                    .overflow_y_scroll()
                                    .px_5()
                                    .py_4()
                                    .child(body),
                            ),
                    ),
                self.enter_animation(),
            ),
        );
        if self.settings_dropdown.is_some() {
            // Any click outside an open select closes it before it can reach
            // another row. The select's menu is deferred, so it paints (and
            // hit-tests) above this layer.
            modal
                .child(kit::hit_layer().on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.settings_dropdown = None;
                        cx.notify();
                    }),
                ))
                .into_any_element()
        } else {
            modal.into_any_element()
        }
    }

    fn settings_terminal(&self, cx: &Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let selection = self.settings.terminal_selection;
        let selection_options = [
            (
                TerminalSelectionAction::CopyAndClear,
                "terminal-selection-clear",
                "Copy and clear selection",
                "复制并取消选中",
            ),
            (
                TerminalSelectionAction::CopyAndKeep,
                "terminal-selection-keep",
                "Copy and keep selection",
                "复制并保留选中",
            ),
            (
                TerminalSelectionAction::KeepOnly,
                "terminal-selection-manual",
                "No automatic action",
                "无操作（保留选中）",
            ),
        ]
        .into_iter()
        .map(|(mode, id, en, zh)| {
            self.settings_menu_option(
                id,
                self.tr(en, zh),
                selection == mode,
                cx,
                move |this, cx| {
                    this.settings.terminal_selection = mode;
                    this.apply_terminal_style(cx);
                    this.save_settings();
                    cx.notify();
                },
            )
        })
        .collect::<Vec<_>>();
        let selection_row = settings_row(
            theme,
            self.tr("On selection", "选中内容时"),
            None,
            self.settings_select(
                "setting-terminal-selection",
                SettingsDropdown::TerminalSelection,
                CONTROL_WIDTH,
                self.terminal_selection_label(selection),
                selection_options,
                cx,
            ),
        );

        let right_click = self.settings.terminal_right_click;
        let right_click_options = [
            (
                TerminalRightClickAction::Paste,
                "terminal-right-click-paste",
                "Paste",
                "粘贴",
            ),
            (
                TerminalRightClickAction::CopyOrPaste,
                "terminal-right-click-copy",
                "Copy selection, otherwise paste",
                "有选中内容时复制，否则粘贴",
            ),
            (
                TerminalRightClickAction::ShowMenu,
                "terminal-right-click-menu",
                "Show menu",
                "显示菜单",
            ),
            (
                TerminalRightClickAction::None,
                "terminal-right-click-none",
                "No action",
                "无操作",
            ),
        ]
        .into_iter()
        .map(|(mode, id, en, zh)| {
            self.settings_menu_option(
                id,
                self.tr(en, zh),
                right_click == mode,
                cx,
                move |this, cx| {
                    this.settings.terminal_right_click = mode;
                    this.apply_terminal_style(cx);
                    this.save_settings();
                    cx.notify();
                },
            )
        })
        .collect::<Vec<_>>();
        let right_click_row = settings_row(
            theme,
            self.tr("Right click", "右键"),
            None,
            self.settings_select(
                "setting-terminal-right-click",
                SettingsDropdown::TerminalRightClick,
                CONTROL_WIDTH,
                self.terminal_right_click_label(right_click),
                right_click_options,
                cx,
            ),
        );

        let middle_click = self.settings.terminal_middle_click;
        let middle_click_options = [
            (
                TerminalMiddleClickAction::None,
                "terminal-middle-click-none",
                "No action",
                "无操作",
            ),
            (
                TerminalMiddleClickAction::Paste,
                "terminal-middle-click-paste",
                "Paste",
                "粘贴",
            ),
            (
                TerminalMiddleClickAction::CopyOrPaste,
                "terminal-middle-click-copy",
                "Copy selection, otherwise paste",
                "有选中内容时复制，否则粘贴",
            ),
        ]
        .into_iter()
        .map(|(mode, id, en, zh)| {
            self.settings_menu_option(
                id,
                self.tr(en, zh),
                middle_click == mode,
                cx,
                move |this, cx| {
                    this.settings.terminal_middle_click = mode;
                    this.apply_terminal_style(cx);
                    this.save_settings();
                    cx.notify();
                },
            )
        })
        .collect::<Vec<_>>();
        let middle_click_row = settings_row(
            theme,
            self.tr("Middle click", "中键"),
            None,
            self.settings_select(
                "setting-terminal-middle-click",
                SettingsDropdown::TerminalMiddleClick,
                CONTROL_WIDTH,
                self.terminal_middle_click_label(middle_click),
                middle_click_options,
                cx,
            ),
        );
        let hint = div()
            .px_3()
            .pb_2()
            .whitespace_normal()
            .text_xs()
            .text_color(rgba(theme.muted))
            .child(self.tr(
                "Copy-or-paste can see a selection only when the selection is kept after release. Show menu opens the pane-title menu from the terminal body. Mouse-aware programs receive the original button event instead.",
                "只有选中后保留高亮，右键/中键才能识别选中内容并执行复制；“显示菜单”会从终端正文打开与窗格标题相同的菜单；程序启用鼠标上报时仍接收原始鼠标事件。",
            ))
            .into_any_element();
        settings_section(
            theme,
            self.tr("TERMINAL", "终端"),
            None,
            vec![selection_row, right_click_row, middle_click_row, hint],
        )
    }

    fn terminal_selection_label(&self, action: TerminalSelectionAction) -> String {
        match action {
            TerminalSelectionAction::CopyAndClear => {
                self.tr("Copy and clear selection", "复制并取消选中")
            }
            TerminalSelectionAction::CopyAndKeep => {
                self.tr("Copy and keep selection", "复制并保留选中")
            }
            TerminalSelectionAction::KeepOnly => {
                self.tr("No automatic action", "无操作（保留选中）")
            }
        }
        .to_string()
    }

    fn terminal_right_click_label(&self, action: TerminalRightClickAction) -> String {
        match action {
            TerminalRightClickAction::Paste => self.tr("Paste", "粘贴"),
            TerminalRightClickAction::CopyOrPaste => self.tr(
                "Copy selection, otherwise paste",
                "有选中内容时复制，否则粘贴",
            ),
            TerminalRightClickAction::ShowMenu => self.tr("Show menu", "显示菜单"),
            TerminalRightClickAction::None => self.tr("No action", "无操作"),
        }
        .to_string()
    }

    fn terminal_middle_click_label(&self, action: TerminalMiddleClickAction) -> String {
        match action {
            TerminalMiddleClickAction::None => self.tr("No action", "无操作"),
            TerminalMiddleClickAction::Paste => self.tr("Paste", "粘贴"),
            TerminalMiddleClickAction::CopyOrPaste => self.tr(
                "Copy selection, otherwise paste",
                "有选中内容时复制，否则粘贴",
            ),
        }
        .to_string()
    }

    fn font_choice_label(&self, choice: &FontChoice, ui: bool) -> String {
        match choice {
            FontChoice::Auto if ui => self.tr("System UI font", "系统界面字体").to_string(),
            FontChoice::Auto => self.tr("Theme font", "跟随主题").to_string(),
            FontChoice::Bundled => self.tr("Bundled Nerd Font", "内置 Nerd 字体").to_string(),
            FontChoice::System(family) => family.clone(),
        }
    }

    fn font_choice_options(
        &self,
        ui: bool,
        current: &FontChoice,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut options = Vec::new();
        let query = self.font_search_query.trim().to_lowercase();
        let matches = |label: &str| query.is_empty() || label.to_lowercase().contains(&query);

        for (choice, label, id) in [
            (
                FontChoice::Auto,
                self.font_choice_label(&FontChoice::Auto, ui),
                if ui {
                    "ui-font-system"
                } else {
                    "code-font-theme"
                },
            ),
            (
                FontChoice::Bundled,
                format!("{} ({TERMINAL_FONT_FAMILY})", self.tr("Bundled", "内置")),
                if ui {
                    "ui-font-bundled"
                } else {
                    "code-font-bundled"
                },
            ),
        ] {
            if !matches(&label) {
                continue;
            }
            let selected = current == &choice;
            options.push(
                self.settings_menu_option(id, label, selected, cx, move |this, cx| {
                    this.apply_font_setting(choice.clone(), ui, cx)
                }),
            );
        }

        let mut selected_system_added = false;
        for family in &self.font_catalog {
            if family.as_ref().eq_ignore_ascii_case(TERMINAL_FONT_FAMILY) {
                continue;
            }
            let selected = current
                .system_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(family));
            if !matches(family) && !selected {
                continue;
            }
            selected_system_added |= selected;
            let choice = FontChoice::System(family.to_string());
            options.push(self.settings_menu_option(
                SharedString::from(format!("{}-font-{family}", if ui { "ui" } else { "code" })),
                family.to_string(),
                selected,
                cx,
                move |this, cx| this.apply_font_setting(choice.clone(), ui, cx),
            ));
        }

        // Keep a saved family visible when it was uninstalled after the app
        // catalog was built; selecting it again repairs a misspelled setting.
        if !selected_system_added
            && let Some(family) = current.system_name()
            && matches(family)
        {
            let choice = current.clone();
            options.insert(
                0,
                self.settings_menu_option(
                    SharedString::from(format!(
                        "{}-font-current-{family}",
                        if ui { "ui" } else { "code" }
                    )),
                    family.to_string(),
                    true,
                    cx,
                    move |this, cx| this.apply_font_setting(choice.clone(), ui, cx),
                ),
            );
        }
        options
    }

    fn font_search_header(&self) -> AnyElement {
        div()
            .px_1()
            .pt_1()
            .child(self.font_search.clone())
            .into_any_element()
    }

    fn settings_appearance(&self, cx: &Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let language = self.settings.language;
        let font_size = self.settings.font_size;
        let language_options = [
            (Language::En, "language-en", "English", "English"),
            (Language::Zh, "language-zh", "中文", "中文"),
        ]
        .into_iter()
        .map(|(value, id, en, zh)| {
            self.settings_menu_option(
                id,
                self.tr(en, zh),
                language == value,
                cx,
                move |this, cx| {
                    this.settings.language = value;
                    this.sync_ssh_secret_tooltip(cx);
                    this.save_settings();
                    cx.notify();
                },
            )
        })
        .collect::<Vec<_>>();
        let language_row = settings_row(
            theme,
            self.tr("Language", "语言"),
            None,
            self.settings_select(
                "setting-language",
                SettingsDropdown::Language,
                CONTROL_WIDTH,
                match language {
                    Language::En => "English",
                    Language::Zh => "中文",
                },
                language_options,
                cx,
            ),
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
        let current_name = theme.data.name.clone();
        let theme_control = self.settings_select(
            "theme-select",
            SettingsDropdown::Theme,
            CONTROL_WIDTH,
            current_name,
            options,
            cx,
        );
        let theme_row = settings_row(theme, self.tr("Theme", "主题"), None, theme_control);

        let font_size_row = settings_row(
            theme,
            self.tr("Terminal font size", "终端字号"),
            None,
            div()
                .w(px(CONTROL_WIDTH))
                .flex()
                .items_center()
                .rounded(px(theme.metrics().radius_md))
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
                        .flex_1()
                        .text_center()
                        .text_sm()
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
                ))
                .into_any_element(),
        );

        let code_font_hint = if let Some(requested) = self.code_font_missing.as_ref() {
            Some((
                SharedString::from(format!(
                    "{} \"{}\" {} {}",
                    self.tr("font", "字体"),
                    requested,
                    self.tr("is not installed; using", "未安装，已回退到"),
                    self.terminal_font
                )),
                theme.warn,
            ))
        } else if matches!(self.settings.code_font, FontChoice::System(_)) {
            Some((
                SharedString::from(self.tr(
                    "A monospaced family keeps terminal columns aligned.",
                    "建议选择等宽字体，以保证终端列对齐。",
                )),
                theme.muted,
            ))
        } else {
            None
        };
        let code_font_label = self.font_choice_label(&self.settings.code_font, false);
        let code_font_row = settings_row(
            theme,
            self.tr("Terminal & editor font", "终端与编辑器字体"),
            code_font_hint,
            self.settings_select_with_header(
                "setting-code-font",
                SettingsDropdown::CodeFont,
                CONTROL_WIDTH,
                code_font_label,
                Some(
                    div()
                        .flex_shrink_0()
                        .font(crate::fonts::code_font(self.terminal_font.clone()))
                        .text_size(px(font_size))
                        .child("Aa")
                        .into_any_element(),
                ),
                Some(self.font_search_header()),
                self.font_choice_options(false, &self.settings.code_font, cx),
                cx,
            ),
        );

        let ui_font_hint = self.ui_font_missing.as_ref().map(|requested| {
            (
                SharedString::from(format!(
                    "{} \"{}\" {} {}",
                    self.tr("font", "字体"),
                    requested,
                    self.tr("is not installed; using", "未安装，已回退到"),
                    self.ui_font
                )),
                theme.warn,
            )
        });
        let ui_font_label = self.font_choice_label(&self.settings.ui_font, true);
        let ui_font_row = settings_row(
            theme,
            self.tr("Interface font", "界面字体"),
            ui_font_hint,
            self.settings_select_with_header(
                "setting-ui-font",
                SettingsDropdown::UiFont,
                CONTROL_WIDTH,
                ui_font_label,
                Some(
                    div()
                        .flex_shrink_0()
                        .font(gpui::font(self.ui_font.clone()))
                        .text_size(crate::ui::ui_size(14.0))
                        .child("Aa")
                        .into_any_element(),
                ),
                Some(self.font_search_header()),
                self.font_choice_options(true, &self.settings.ui_font, cx),
                cx,
            ),
        );

        // Interface font size: a window-wide rem scale for the chrome, lists,
        // editor and diff. The terminal has its own size row above.
        let ui_font_size = self.settings.ui_font_size;
        let ui_font_size_row = settings_row(
            theme,
            self.tr("Interface font size", "界面字号"),
            None,
            div()
                .w(px(CONTROL_WIDTH))
                .flex()
                .items_center()
                .rounded(px(theme.metrics().radius_md))
                .border(px(theme.metrics().border_width))
                .border_color(rgba(theme.border_strong))
                .bg(rgba(theme.input_bg))
                .child(stepper_button(
                    theme,
                    "ui-font-smaller",
                    "−",
                    cx.listener(|this, _event, _window, cx| {
                        this.settings.ui_font_size =
                            (this.settings.ui_font_size - 1.0).max(cob_config::MIN_UI_FONT_SIZE);
                        this.save_settings();
                        cx.notify();
                    }),
                ))
                .child(
                    div()
                        .flex_1()
                        .text_center()
                        .text_sm()
                        .text_color(rgba(theme.text))
                        .child(format!("{ui_font_size:.0} px")),
                )
                .child(stepper_button(
                    theme,
                    "ui-font-larger",
                    "+",
                    cx.listener(|this, _event, _window, cx| {
                        this.settings.ui_font_size =
                            (this.settings.ui_font_size + 1.0).min(cob_config::MAX_UI_FONT_SIZE);
                        this.save_settings();
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        );

        // Corner radius: one control for every rounded surface. `None` follows
        // the theme; the first step stores a per-machine override.
        let effective_radius = self
            .settings
            .corner_radius
            .unwrap_or_else(|| theme.metrics().radius_sm);
        let corner_radius_row = settings_row(
            theme,
            self.tr("Corner radius", "圆角"),
            None,
            div()
                .w(px(CONTROL_WIDTH))
                .flex()
                .items_center()
                .rounded(px(theme.metrics().radius_md))
                .border(px(theme.metrics().border_width))
                .border_color(rgba(theme.border_strong))
                .bg(rgba(theme.input_bg))
                .child(stepper_button(
                    theme,
                    "corner-radius-smaller",
                    "−",
                    cx.listener(|this, _event, _window, cx| {
                        // Read at click time, not from the render snapshot: two
                        // fast clicks must not both start from the same old
                        // value.
                        let current = this
                            .settings
                            .corner_radius
                            .unwrap_or_else(|| this.theme.metrics().radius_sm);
                        this.settings.corner_radius =
                            Some((current - 1.0).max(cob_config::MIN_CORNER_RADIUS));
                        this.apply_corner_radius(cx);
                        this.save_settings();
                        cx.notify();
                    }),
                ))
                .child(
                    div()
                        .flex_1()
                        .text_center()
                        .text_sm()
                        .text_color(rgba(theme.text))
                        .child(format!("{effective_radius:.0} px")),
                )
                .child(stepper_button(
                    theme,
                    "corner-radius-larger",
                    "+",
                    cx.listener(|this, _event, _window, cx| {
                        let current = this
                            .settings
                            .corner_radius
                            .unwrap_or_else(|| this.theme.metrics().radius_sm);
                        this.settings.corner_radius =
                            Some((current + 1.0).min(cob_config::MAX_CORNER_RADIUS));
                        this.apply_corner_radius(cx);
                        this.save_settings();
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        );

        // A platform with no compositor backdrop (Linux today) gets the switch
        // disabled and a short notice: flipping it would only record a
        // preference that cannot take effect. A software renderer is not such a
        // case — DWM still composites the acrylic on WARP, so the switch stays
        // available there.
        let material_available = crate::backdrop::material_support();
        let material_on = material_available && self.settings.window_material;
        let material_hint = (!material_available).then(|| {
            self.tr(
                "The frosted window is not available in this environment.",
                "当前环境不支持毛玻璃效果。",
            )
        });
        let window_row = self.settings_toggle_row(
            "window-material",
            self.tr("Frosted window", "毛玻璃窗口"),
            !material_available,
            material_on,
            SettingsToggle::WindowMaterial,
            cx,
        );
        let window_hint = material_hint.map(|hint| {
            div()
                .px_3()
                .pb_2()
                .whitespace_normal()
                .text_xs()
                .text_color(rgba(theme.muted))
                .child(hint)
                .into_any_element()
        });
        // Blur off is clear glass: the window stays see-through and the opacity
        // slider alone decides what shows, as ELYTerminal's blur switch does.
        let blur_row = self.settings_toggle_row(
            "window-blur",
            self.tr("Background blur", "背景模糊"),
            !material_on,
            material_on && self.settings.window_blur,
            SettingsToggle::WindowBlur,
            cx,
        );
        // The legacy accent acrylic exists only where DWM also offers the
        // system backdrop (Windows 11 22H2+). Windows 10 has just the legacy
        // path, and macOS/Linux have neither, so the row stays hidden there.
        // It is meaningless while the backdrop does not blur.
        let clear_acrylic_row = (cfg!(target_os = "windows")
            && crate::backdrop::backend() == crate::backdrop::Backdrop::SystemBackdrop)
            .then(|| {
                self.settings_toggle_row(
                    "clear-acrylic",
                    self.tr("Clear acrylic (legacy)", "清透 Acrylic（legacy）"),
                    !material_on || !self.settings.window_blur,
                    // Show the stored choice even while blur hides it: the
                    // legacy acrylic is suppressed then and resumes unchanged.
                    material_on && self.settings.clear_acrylic,
                    SettingsToggle::ClearAcrylic,
                    cx,
                )
            });
        // The theme's own alpha is the default; the slider stores a per-machine
        // override only once the user moves it, so switching themes keeps
        // their intended opacity until the user chooses one.
        let opacity_enabled = material_on && self.theme.material().is_some();
        let effective_opacity = self.settings.window_opacity.unwrap_or_else(|| {
            self.theme
                .material()
                .map_or(theme::Material::DEFAULT_WINDOW_ALPHA, |material| {
                    material.window_alpha
                })
        });
        let opacity_fraction = ((effective_opacity - cob_config::MIN_WINDOW_OPACITY)
            / (1.0 - cob_config::MIN_WINDOW_OPACITY))
            .clamp(0.0, 1.0);
        let opacity_entity = cx.entity();
        let opacity_change = {
            let entity = opacity_entity.clone();
            move |fraction: f32, _window: &mut gpui::Window, cx: &mut gpui::App| {
                // One percent is the visible step; rounding also stops a
                // full-window repaint for pointer noise the user cannot see.
                let opacity = ((cob_config::MIN_WINDOW_OPACITY
                    + fraction * (1.0 - cob_config::MIN_WINDOW_OPACITY))
                    * 100.0)
                    .round()
                    / 100.0;
                entity.update(cx, |this, cx| {
                    if this.settings.window_opacity == Some(opacity) {
                        return;
                    }
                    this.settings.window_opacity = Some(opacity);
                    cx.notify();
                });
            }
        };
        let opacity_commit = {
            let entity = opacity_entity;
            move |_window: &mut gpui::Window, cx: &mut gpui::App| {
                entity.update(cx, |this, _cx| this.save_settings());
            }
        };
        let opacity_control = div()
            .flex()
            .items_center()
            .gap_2()
            .child(kit::slider(
                "window-opacity",
                &self.theme,
                opacity_fraction,
                160.0,
                opacity_enabled,
                opacity_change,
                opacity_commit,
            ))
            .child(
                div()
                    .w(px(36.0))
                    .text_right()
                    .text_xs()
                    .text_color(rgba(if opacity_enabled {
                        self.theme.text_secondary
                    } else {
                        self.theme.disabled
                    }))
                    .child(format!("{:.0}%", effective_opacity * 100.0)),
            )
            .into_any_element();
        // The disabled slider is self-explanatory; only the two cases the user
        // cannot infer from the row (platform support, theme without material)
        // keep a hint.
        let opacity_hint = if opacity_enabled {
            None
        } else {
            material_hint
                .map(|hint| (SharedString::from(hint), self.theme.faint))
                .or_else(|| {
                    self.settings.window_material.then(|| {
                        (
                            SharedString::from(self.tr(
                                "This theme has no [material] section",
                                "当前主题没有 [material] 段",
                            )),
                            self.theme.faint,
                        )
                    })
                })
        };
        let opacity_row = settings_row(
            theme,
            self.tr("Window opacity", "窗口不透明度"),
            opacity_hint,
            opacity_control,
        );
        let panes_row = self.settings_toggle_row(
            "frosted-panes",
            self.tr("Frosted terminal", "毛玻璃终端"),
            !material_on,
            material_on && self.settings.frosted_panes,
            SettingsToggle::FrostedPanes,
            cx,
        );
        let editor_row = self.settings_toggle_row(
            "frosted-editor",
            self.tr("Frosted editor", "毛玻璃编辑器"),
            !material_on,
            material_on && self.settings.frosted_editor,
            SettingsToggle::FrostedEditor,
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
        rows.push(code_font_row);
        rows.push(ui_font_size_row);
        rows.push(ui_font_row);
        rows.push(corner_radius_row);
        rows.push(window_row);
        rows.extend(window_hint);
        rows.push(blur_row);
        rows.extend(clear_acrylic_row);
        rows.push(opacity_row);
        rows.push(panes_row);
        rows.push(editor_row);

        settings_section(theme, self.tr("APPEARANCE", "外观"), None, rows)
    }

    fn settings_editor(&self, cx: &Context<Self>) -> AnyElement {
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
                CONTROL_WIDTH,
                self.auto_save_label(auto_save),
                auto_save_options,
                cx,
            ),
        );
        let drawer_row = self.settings_toggle_row(
            "setting-editor-drawer",
            self.tr("Use editor drawer", "使用编辑器抽屉"),
            false,
            self.settings.editor_mode == EditorMode::Drawer,
            SettingsToggle::EditorDrawer,
            cx,
        );
        let navigation_row = self.settings_toggle_row(
            "setting-navigation-arrows",
            self.tr("Show back/forward arrows", "显示前进后退箭头"),
            false,
            self.settings.navigation_enabled,
            SettingsToggle::NavigationArrows,
            cx,
        );
        let rows = vec![drawer_row, navigation_row, auto_save_row];
        settings_section(theme, self.tr("EDITOR", "编辑器"), None, rows)
    }

    fn settings_remote(&self, cx: &Context<Self>) -> AnyElement {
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
                CONTROL_WIDTH,
                self.ssh_timeout_label(current),
                timeout_options,
                cx,
            ),
        );
        let multi_host_row = self.settings_toggle_row(
            "setting-multi-host-window",
            self.tr("Multi-Hosts Mode", "Multi-Hosts模式"),
            false,
            self.settings.multi_host_window,
            SettingsToggle::MultiHostWindow,
            cx,
        );
        let multi_host_hint = div()
            .px_3()
            .pb_2()
            .whitespace_normal()
            .text_xs()
            .text_color(rgba(theme.muted))
            .child(self.tr(
                "Manages multiple SSH hosts in one remote window, with separate workspaces and sessions for each host.",
                "在同一远程窗口中管理多台 SSH 主机，每台主机保留独立的工作区与会话。",
            ))
            .into_any_element();
        settings_section(
            theme,
            self.tr("SSH CONNECTIONS", "SSH 连接"),
            None,
            vec![row, multi_host_row, multi_host_hint],
        )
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
                && !value.is_empty()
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
        let requirements = div()
            .max_w(px(390.0))
            .whitespace_normal()
            .text_right()
            .text_xs()
            .text_color(rgba(theme.muted))
            .child(self.tr(
                "Windows 10 22H2 / Windows 11 (x64) · Direct3D 11 graphics driver",
                "Windows 10 22H2 / Windows 11（x64）· Direct3D 11 显卡驱动",
            ))
            .into_any_element();
        // Which VT kernel this build linked, so a bug report says it without
        // asking the user to read the build flags. The const comes from the
        // build script, so a target that could not link libghostty-vt reports
        // alacritty even though the feature was requested.
        let kernel = if cob_term::GHOSTTY_BACKEND {
            self.tr(
                "libghostty-vt 1.0.1 (MIT, experimental)",
                "libghostty-vt 1.0.1（MIT，实验）",
            )
        } else {
            self.tr("alacritty_terminal 0.26", "alacritty_terminal 0.26")
        };
        let rows = vec![
            settings_row(
                theme,
                self.tr("Software", "软件名称"),
                None,
                value(cob_brand::NAME.to_string()),
            ),
            settings_row(
                theme,
                self.tr("Version", "版本号"),
                None,
                value(cob_brand::VERSION.to_string()),
            ),
            settings_row(
                theme,
                self.tr("Terminal kernel", "终端内核"),
                None,
                value(kernel.to_string()),
            ),
            settings_row(
                theme,
                self.tr("System requirements", "运行环境要求"),
                None,
                requirements,
            ),
        ];
        settings_section(theme, self.tr("ABOUT SOFTWARE", "关于软件"), None, rows)
    }

    /// Human label for a shortcut action id, so the list reads as actions
    /// instead of raw settings keys.
    fn shortcut_label(&self, action: &str) -> String {
        match action {
            "palette" => self.tr("Command palette", "命令面板"),
            "settings" => self.tr("Settings", "设置"),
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
            "format_document" => self.tr("Format JSON", "格式化 JSON"),
            "find" => self.tr("Find", "查找"),
            "replace" => self.tr("Replace", "替换"),
            "terminal_copy" => self.tr("Terminal: copy", "终端：复制"),
            "terminal_paste" => self.tr("Terminal: paste", "终端：粘贴"),
            "terminal_beginning_of_line" => {
                self.tr("Terminal: beginning of line", "终端：移到行首")
            }
            "terminal_end_of_line" => self.tr("Terminal: end of line", "终端：移到行尾"),
            "terminal_delete_to_start" => {
                self.tr("Terminal: delete to line start", "终端：删除到行首")
            }
            "terminal_delete_to_end" => self.tr("Terminal: delete to line end", "终端：删除到行尾"),
            "terminal_delete_word" => {
                self.tr("Terminal: delete previous word", "终端：删除前一个词")
            }
            "terminal_reverse_search" => self.tr("Terminal: reverse search", "终端：反向搜索历史"),
            "terminal_clear_screen" => self.tr("Terminal: clear screen", "终端：清屏"),
            "terminal_yank" => self.tr("Terminal: yank", "终端：粘贴已删除文本"),
            "new_window" => self.tr("New window", "新建窗口"),
            other => other,
        }
        .to_string()
    }

    /// Confirmation for the restore-default shortcut button. It rewrites saved
    /// settings immediately, so a stray click must not apply it silently.
    pub(super) fn settings_reset_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.pending_settings_reset.is_none() {
            return div().into_any_element();
        }
        let (title, body) = (
            self.tr("Restore default shortcuts?", "恢复默认快捷键？"),
            self.tr(
                "All shortcuts return to their default keys; custom bindings are lost.",
                "所有快捷键恢复默认组合键，自定义绑定会丢失。",
            ),
        );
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

/// Keep gpui-kit's component theme in step with the 0.x display snapshot. The
/// terminal's ANSI palette stays in `cob-theme`; gpui-kit only owns the chrome,
/// fonts and scrollbar tokens shared by the reusable widget.
fn install_kit_theme(
    snapshot: &theme::ThemeSnapshot,
    ui_font: &SharedString,
    code_font: &SharedString,
    cx: &mut gpui::App,
) {
    use gpui::{Hsla, rgb};
    use gpui_kit::component::{Theme, ThemeMode};

    let color = |value| Hsla::from(rgb(value));
    Theme::update(cx, |theme| {
        theme.mode = if snapshot.data.scheme.is_dark() {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme.background = color(snapshot.bg);
        theme.foreground = color(snapshot.text);
        theme.border = color(snapshot.border_soft);
        theme.muted = color(snapshot.panel_alt);
        theme.muted_foreground = color(snapshot.text_secondary);
        theme.popover = color(snapshot.panel_alt);
        theme.primary = color(snapshot.accent);
        theme.selection = color(snapshot.selection());
        theme.scrollbar_thumb = color(snapshot.faint);
        theme.scrollbar_thumb_hover = color(snapshot.muted);
        theme.danger = color(snapshot.danger_bg);
        theme.danger_foreground = color(snapshot.danger_text);
        theme.caret = color(snapshot.accent);
        theme.font_family = ui_font.clone();
        theme.mono_font_family = code_font.clone();
        theme.radius = px(snapshot.metrics().radius_sm);
        theme.radius_lg = px(snapshot.metrics().radius_md);
    });
}

fn kit_selection(
    action: cob_config::TerminalSelectionAction,
) -> cob_xterm::TerminalSelectionAction {
    match action {
        cob_config::TerminalSelectionAction::CopyAndClear => {
            cob_xterm::TerminalSelectionAction::CopyAndClear
        }
        cob_config::TerminalSelectionAction::CopyAndKeep => {
            cob_xterm::TerminalSelectionAction::CopyAndKeep
        }
        cob_config::TerminalSelectionAction::KeepOnly => {
            cob_xterm::TerminalSelectionAction::KeepOnly
        }
    }
}

fn kit_right_click(
    action: cob_config::TerminalRightClickAction,
) -> cob_xterm::TerminalRightClickAction {
    match action {
        cob_config::TerminalRightClickAction::Paste => cob_xterm::TerminalRightClickAction::Paste,
        cob_config::TerminalRightClickAction::CopyOrPaste => {
            cob_xterm::TerminalRightClickAction::CopyOrPaste
        }
        cob_config::TerminalRightClickAction::ShowMenu => {
            cob_xterm::TerminalRightClickAction::ShowMenu
        }
        cob_config::TerminalRightClickAction::None => cob_xterm::TerminalRightClickAction::None,
    }
}

fn kit_middle_click(
    action: cob_config::TerminalMiddleClickAction,
) -> cob_xterm::TerminalMiddleClickAction {
    match action {
        cob_config::TerminalMiddleClickAction::None => cob_xterm::TerminalMiddleClickAction::None,
        cob_config::TerminalMiddleClickAction::Paste => cob_xterm::TerminalMiddleClickAction::Paste,
        cob_config::TerminalMiddleClickAction::CopyOrPaste => {
            cob_xterm::TerminalMiddleClickAction::CopyOrPaste
        }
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

/// A quiet heading between groups in the settings navigation rail.
fn settings_nav_group(theme: &theme::ThemeSnapshot, title: impl Into<SharedString>) -> AnyElement {
    let title: SharedString = title.into();
    div()
        .px_2()
        .pt_3()
        .pb_1()
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(rgba(theme.faint))
        .child(title)
        .into_any_element()
}

/// Group order for the shortcut list: navigation, editing, terminal, tabs,
/// panes,
/// layout and windows. Unknown actions sort last.
fn shortcut_rank(action: &str) -> u8 {
    match action {
        "palette" | "settings" | "quick_open" => 0,
        "save" => 1,
        "find" | "replace" | "markdown_preview" | "format_document" => 2,
        "terminal_copy"
        | "terminal_paste"
        | "terminal_beginning_of_line"
        | "terminal_end_of_line"
        | "terminal_delete_to_start"
        | "terminal_delete_to_end"
        | "terminal_delete_word"
        | "terminal_reverse_search"
        | "terminal_clear_screen"
        | "terminal_yank" => 3,
        "go_back" | "go_forward" => 4,
        "new_tab" | "next_tab" | "prev_tab" => 5,
        "split_right" | "split_down" | "close_pane" | "focus_pane" => 6,
        "toggle_sidebar" | "toggle_dock" => 7,
        "new_window" => 8,
        _ => 10,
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
