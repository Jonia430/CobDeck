//! Key routing and configurable shortcuts.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

impl CobDeckApp {
    pub(super) fn capture_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.is_held {
            return;
        }
        let keystroke = &event.keystroke;
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        let key = keystroke.key.to_ascii_lowercase();
        let typed = keystroke
            .key_char
            .as_deref()
            .and_then(|text| text.chars().next())
            .or_else(|| keystroke.key.chars().next());

        if self.startup_remote.is_some() {
            if key == "escape" {
                self.cancel_remote_restore(window, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        if self.pending_app_close {
            if key == "escape" {
                self.pending_app_close = false;
                cx.notify();
            } else if key == "enter" {
                window.remove_window();
            }
            cx.stop_propagation();
            return;
        }

        if self.pending_terminal_close.is_some() {
            if key == "escape" {
                self.pending_terminal_close = None;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // The palette is a top-level overlay and must own Escape even when a
        // dialog or an inline editor left stale state behind. Keeping this
        // before the other modal branches is what makes Esc always close it.
        if self.palette_open {
            let handled = match key.as_str() {
                "escape" => {
                    self.close_palette(window, cx);
                    true
                }
                "up" => {
                    if self.palette_index > 0 {
                        self.palette_index -= 1;
                    }
                    true
                }
                "down" => {
                    if self.palette_index + 1 < self.palette_results.len() {
                        self.palette_index += 1;
                    }
                    true
                }
                "enter" => {
                    self.palette_execute(self.palette_index, window, cx);
                    true
                }
                "k" | "p" if ctrl => {
                    self.close_palette(window, cx);
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
            }
            return;
        }

        // The reset confirmation can be opened from the shortcut row that is
        // currently recording, so it has to win over the recorder: otherwise
        // the first Esc only cancels recording and a keystroke rebinds behind
        // the dialog.
        if self.pending_settings_reset.is_some() {
            if key == "escape" {
                self.cancel_settings_reset(cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if let Some(action) = self.recording_shortcut.clone() {
            if key == "escape" {
                self.recording_shortcut = None;
            } else if ctrl || keystroke.modifiers.alt || keystroke.modifiers.platform {
                let chord = format_shortcut(keystroke);
                self.settings.shortcuts.insert(action, chord);
                self.recording_shortcut = None;
                self.save_settings();
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.agent_explain_open {
            if key == "escape" {
                self.agent_explain_open = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        if self.pending_discard.is_some() {
            if key == "escape" {
                self.pending_discard = None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.pending_move_conflict.is_some() {
            if key == "escape" {
                self.pending_move_conflict = None;
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" {
                // The non-destructive choice is the default, matching the
                // focused "Keep both" button.
                self.resolve_move_conflict(false, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.pending_workspace_close.is_some() {
            if key == "escape" {
                self.pending_workspace_close = None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.pending_host_action.is_some() {
            if key == "escape" {
                self.pending_host_action = None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.new_tab_input.is_some() {
            if key == "escape" {
                self.new_tab_input = None;
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" {
                self.commit_new_tab(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.pending_ssh_delete.is_some() {
            if key == "escape" {
                self.cancel_delete_saved_ssh(cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.show_ssh_picker {
            if kit::is_dismiss_key(&key) {
                self.close_ssh_picker(cx);
                cx.stop_propagation();
                cx.notify();
            } else if let Some(row_key) = kit::classify_key(
                &key,
                kit::RowModifiers {
                    ctrl,
                    alt: keystroke.modifiers.alt,
                    shift,
                },
            ) {
                self.handle_ssh_picker_key(row_key, window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.show_ssh {
            if key == "escape" {
                self.close_ssh(cx);
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" && !self.ssh.busy {
                self.connect_ssh(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.workspace_input.is_some() {
            if key == "escape" {
                self.workspace_input = None;
                self.workspace_error = None;
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" {
                self.commit_workspace(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        // The inline FILES editor owns Enter/Escape; every other key still
        // reaches its text field. Returning here also keeps global shortcuts
        // (F2, Delete, Ctrl+W, ...) from firing while a name is being typed.
        let inline_state = self.inline_file_edit.as_ref().map(|edit| {
            let input = edit.input.read(cx);
            (input.is_focused(window), input.is_composing())
        });
        if let Some((focused, composing)) = inline_state {
            if focused {
                // Enter/Escape belong to the IME while a composition is active.
                if composing {
                    return;
                }
                if key == "escape" {
                    self.clear_inline_file_error();
                    self.inline_file_edit = None;
                    window.focus(&self.files_focus);
                    cx.stop_propagation();
                    cx.notify();
                } else if key == "enter" {
                    self.commit_inline_file_edit(window, cx);
                    if self.inline_file_edit.is_none() {
                        window.focus(&self.files_focus);
                    }
                    cx.stop_propagation();
                }
                return;
            }
            // Focus moved elsewhere (editor, terminal, tab). Drop the stale
            // editor instead of swallowing the next shortcut; Escape still
            // cancels explicitly.
            self.clear_inline_file_error();
            self.inline_file_edit = None;
            cx.notify();
            if key == "escape" {
                cx.stop_propagation();
                return;
            }
        }

        if self.file_dialog.is_some() {
            if key == "escape" {
                self.file_dialog = None;
                self.file_error = None;
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" {
                self.commit_file_dialog(cx);
                cx.stop_propagation();
            }
            return;
        }

        // The sidebar workspace tree owns arrows/Enter while it has focus.
        if self.workspace_focus.is_focused(window)
            && !self.modal_is_open()
            && let Some(row_key) = kit::classify_key(
                &key,
                kit::RowModifiers {
                    ctrl,
                    alt: keystroke.modifiers.alt,
                    shift,
                },
            )
        {
            self.handle_workspace_tree_key(row_key, window, cx);
            cx.stop_propagation();
            return;
        }

        // Ctrl+Enter commits from the SCM input, matching VS Code.
        if ctrl && key == "enter" && self.git_message.read(cx).is_focused(window) {
            self.git_commit(cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // F2/Delete follow VS Code only while the FILES tree itself has focus,
        // so a focused terminal still receives those keys.
        if self.show_dock
            && self.dock_tab == DockTab::Files
            && self.files_focus.is_focused(window)
            && !self.modal_is_open()
        {
            let remote = self.active_remote().is_some();
            if ctrl && !shift && key == "a" {
                if remote {
                    self.tree.explorer.select_all_visible();
                } else {
                    self.tree.explorer.select_all_visible();
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if ctrl && !shift && (key == "c" || key == "x") {
                let paths = if remote {
                    self.tree.explorer.selected_paths()
                } else {
                    self.tree.explorer.selected_paths()
                };
                if !paths.is_empty() {
                    // Copy and cut both reach the OS clipboard; a cut adds the
                    // preferred-drop-effect format so Explorer moves the files.
                    self.write_local_files_to_system_clipboard(&paths, remote, key == "x");
                    self.file_clipboard = Some(FileClipboard {
                        paths,
                        cut: key == "x",
                        remote,
                    });
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if ctrl && !shift && key == "v" {
                let can_paste = self.file_clipboard.as_ref().is_some_and(|clipboard| {
                    clipboard.remote == remote && !clipboard.paths.is_empty()
                });
                if can_paste {
                    let target = self.paste_target_from_selection(remote);
                    self.paste_files(target, cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !remote && ctrl && !shift && key == "z" {
                self.undo_file_operation(cx);
                cx.stop_propagation();
                return;
            }
            match key.as_str() {
                "f2" => {
                    self.start_inline_file_rename(remote, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "delete" => {
                    let selected = if remote {
                        self.tree.selected_path().map(str::to_string)
                    } else {
                        self.tree.selected_path().map(str::to_string)
                    };
                    if let Some(path) = selected {
                        self.open_file_delete_dialog(path, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
            // Movement and activation for the FILES tree come from the same
            // kit semantics as the other lists; only the effects are local.
            if let Some(row_key) = kit::classify_key(
                &key,
                kit::RowModifiers {
                    ctrl,
                    alt: keystroke.modifiers.alt,
                    shift,
                },
            ) {
                self.handle_files_row_key(row_key, shift, window, cx);
                cx.stop_propagation();
                return;
            }
        }

        // GIT and SEARCH lists use the same kit semantics; each list is only
        // keyboard-owned while its panel is visible and it has focus.
        if self.show_dock && !self.modal_is_open() {
            let rows = kit::classify_key(
                &key,
                kit::RowModifiers {
                    ctrl,
                    alt: keystroke.modifiers.alt,
                    shift,
                },
            );
            if let Some(row_key) = rows {
                match self.dock_tab {
                    DockTab::Git if self.git_focus.is_focused(window) => {
                        self.handle_git_row_key(row_key, shift, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    DockTab::Search if self.search_focus.is_focused(window) => {
                        self.handle_search_row_key(row_key, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
        }

        // A focused terminal owns bare Ctrl+letter chords: readline-style
        // shells bind them to editing commands (Ctrl+A/E/K/U/W, history
        // navigation, ...). App shortcuts keep working with Shift or Alt, and
        // Ctrl+Shift+P still opens the palette.
        let terminal_focused = self.terminal_has_focus(window, cx);
        let terminal_shell_focused = self
            .panes
            .values()
            .any(|pane| pane.view.read(cx).focus_handle.is_focused(window));
        // Terminal actions are the one exception: a focused pane must execute
        // the configured Ctrl+letter action even though the same chord would
        // otherwise be passed straight to readline.
        if terminal_shell_focused
            && !self.prefix_active
            && !self.modal_is_open()
            && let Some(action) = self.single_shortcut_action(keystroke)
            && TerminalCommand::from_shortcut(&action).is_some()
            && terminal_shortcut_applies(&action, keystroke)
        {
            self.execute_shortcut(&action, keystroke, window, cx);
            cx.stop_propagation();
            return;
        }
        if terminal_focused
            && keystroke.modifiers.control
            && keystroke.modifiers.alt
            && !shift
            && !keystroke.modifiers.platform
            && key == "b"
        {
            // Ctrl+B belongs to the shell (backward-char), so the pane prefix
            // moves to Ctrl+Alt+B while a terminal has focus.
            self.prefix_active = true;
            self.prefix_since = Instant::now();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if terminal_focused
            && keystroke.modifiers.control
            && !shift
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && is_readline_control_key(&key)
        {
            return;
        }

        // An open dialog or popup owns the keyboard: no shortcut may reach the
        // surface underneath it.
        if !self.prefix_active && !self.modal_is_open() {
            if let Some(action) = self.single_shortcut_action(keystroke) {
                // A focused terminal owns Alt+Arrow (word-wise movement in a
                // shell), Ctrl+Shift+V (paste) and Ctrl+F/H (its own search and
                // backspace).
                let editor_only = matches!(
                    action.as_str(),
                    "go_back" | "go_forward" | "markdown_preview" | "find" | "replace"
                );
                let terminal_action = TerminalCommand::from_shortcut(&action).is_some();
                if !(editor_only && terminal_focused)
                    && (!terminal_action || terminal_shell_focused)
                    && terminal_shortcut_applies(&action, keystroke)
                {
                    self.execute_shortcut(&action, keystroke, window, cx);
                    cx.stop_propagation();
                    return;
                }
            }
        }

        // While the find bar is open it owns Escape (close it instead of
        // closing the file) and Enter / F3 (next and previous match).
        if self.find.open && !self.modal_is_open() {
            let find_focused = self.find.query.read(cx).is_focused(window)
                || self.find.replacement.read(cx).is_focused(window);
            match key.as_str() {
                "escape" => {
                    self.close_find(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" if find_focused => {
                    self.find_step(!shift, cx);
                    cx.stop_propagation();
                    return;
                }
                "f3" => {
                    self.find_step(!shift, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // F4 walks the SEARCH result list even after the editor took focus,
        // which is how VS Code's search navigation behaves.
        if key == "f4" && !self.modal_is_open() && !self.file_search.results.is_empty() {
            self.search_next_hit(!shift, window, cx);
            cx.stop_propagation();
            return;
        }

        if self.context_menu.is_some() {
            if key == "escape" {
                self.context_menu = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if key == "up" || key == "down" {
                let actions = self.context_menu_actions.borrow();
                let enabled: Vec<usize> = actions
                    .iter()
                    .enumerate()
                    .filter_map(|(index, action)| action.enabled.then_some(index))
                    .collect();
                let current = self
                    .context_menu
                    .as_ref()
                    .and_then(|menu| menu.selected)
                    .and_then(|selected| enabled.iter().position(|&index| index == selected));
                if let Some(next) = context_menu::next_enabled_index(&enabled, current, key == "up")
                    && let Some(menu) = self.context_menu.as_mut()
                {
                    menu.selected = Some(next);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if key == "enter" {
                let action = self
                    .context_menu
                    .as_ref()
                    .and_then(|menu| menu.selected)
                    .and_then(|selected| {
                        self.context_menu_actions
                            .borrow()
                            .get(selected)
                            .filter(|action| action.enabled)
                            .map(|action| action.run.clone())
                    });
                if let Some(action) = action {
                    self.context_menu = None;
                    action(self, window, cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            // The menu is modal: other keys must not reach the panes.
            cx.stop_propagation();
            return;
        }

        if self.custom_agent_form.is_some() {
            if key == "escape" {
                self.custom_agent_form = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            // Enter submits unless an IME composition is active.
            let composing = self.custom_agent_form.as_ref().is_some_and(|form| {
                form.id.read(cx).is_composing()
                    || form.name.read(cx).is_composing()
                    || form.bin.read(cx).is_composing()
                    || form.args.read(cx).is_composing()
            });
            if key == "enter" && !composing {
                self.save_custom_agent(cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if let Some(view) = self.hunks.as_ref() {
            match key.as_str() {
                "escape" => {
                    self.hunks = None;
                    cx.stop_propagation();
                    cx.notify();
                }
                "up" | "down" => {
                    let len = view.hunks.len();
                    if len > 0 {
                        self.hunk_selection = if key == "up" {
                            self.hunk_selection.saturating_sub(1)
                        } else {
                            (self.hunk_selection + 1).min(len - 1)
                        };
                        self.hunk_scroll.scroll_to_item(self.hunk_selection);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                "enter" => {
                    let index = self.hunk_selection;
                    if index < view.hunks.len() {
                        self.apply_hunk(index, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
                _ => {}
            }
            return;
        }

        if let Some(state) = self.rename.as_ref() {
            // Enter belongs to the IME while a composition is active.
            let composing = state.input.read(cx).is_composing();
            if !composing && key == "enter" {
                self.commit_rename(cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if key == "escape" {
                self.rename = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            // Other keys belong to the name field.
            return;
        }

        if self.editor_fullscreen && key == "escape" && !self.modal_is_open() {
            self.editor_fullscreen = false;
            self.focus_editor_pending = true;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.file_search.input.read(cx).is_focused(window) {
            let handled = match key.as_str() {
                "escape" => {
                    self.clear_file_search(cx);
                    self.focus_active(window, cx);
                    true
                }
                "enter" => {
                    self.open_file_search_hit(self.file_search.index, window, cx);
                    true
                }
                "up" => {
                    if self.file_search.index > 0 {
                        self.file_search.index -= 1;
                    }
                    true
                }
                "down" => {
                    if self.file_search.index + 1 < self.file_search.results.len() {
                        self.file_search.index += 1;
                    }
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }

        if self.file_search.replace.read(cx).is_focused(window) {
            let handled = match key.as_str() {
                "escape" => {
                    self.file_search.replace_open = false;
                    self.file_search
                        .replace
                        .update(cx, |input, cx| input.clear(cx));
                    self.file_search.input.read(cx).focus(window);
                    true
                }
                "enter" => {
                    self.replace_all_file_search(cx);
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }

        if ctrl && (key == "k" || key == "p") {
            self.open_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && key == "," {
            if self.show_settings {
                self.close_settings(cx);
            } else {
                self.open_settings(cx);
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.show_settings {
            if key == "escape" {
                if self.settings_dropdown.is_some() {
                    self.settings_dropdown = None;
                } else if self.custom_agent_form.is_some() {
                    self.custom_agent_form = None;
                } else {
                    self.close_settings(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.show_ssh
            || self.show_ssh_picker
            || self.rename.is_some()
            || self.workspace_input.is_some()
            || self.file_dialog.is_some()
        {
            return;
        }

        if self.prefix_active {
            if self.prefix_since.elapsed() > Duration::from_millis(1800) {
                self.prefix_active = false;
                cx.notify();
                return;
            }
            let handled = if keystroke.key == "down" {
                self.focus_next_pane(true, window, cx);
                true
            } else if keystroke.key == "up" {
                self.focus_next_pane(false, window, cx);
                true
            } else {
                match typed {
                    Some('%') => {
                        self.split_active(SplitDirection::Row, window, cx);
                        true
                    }
                    Some('"') => {
                        self.split_active(SplitDirection::Column, window, cx);
                        true
                    }
                    Some('x') => {
                        if let Some((_, pane_id)) = self.active_ids() {
                            self.close_pane(&pane_id, cx);
                        }
                        true
                    }
                    Some('c') => {
                        self.spawn_local_tab(window, cx);
                        true
                    }
                    Some('n') => {
                        self.next_tab(true, window, cx);
                        true
                    }
                    Some('p') => {
                        self.next_tab(false, window, cx);
                        true
                    }
                    _ => false,
                }
            };
            self.prefix_active = false;
            if handled {
                cx.stop_propagation();
            }
            cx.notify();
            return;
        }

        if ctrl && !shift && key == "b" {
            self.prefix_active = true;
            self.prefix_since = Instant::now();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ctrl && shift && key == "b" {
            self.sidebar_open = !self.sidebar_open;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ctrl && shift && key == "e" {
            self.show_dock = !self.show_dock;
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// Actions `execute_shortcut` knows. A profile can name anything; a chord
    /// bound to an unknown action must fall through to the pane instead of
    /// being swallowed by the dispatcher.
    fn is_shortcut_action(action: &str) -> bool {
        matches!(
            action,
            "new_window"
                | "new_tab"
                | "split_right"
                | "split_down"
                | "close_pane"
                | "next_tab"
                | "prev_tab"
                | "toggle_sidebar"
                | "toggle_dock"
                | "palette"
                | "quick_open"
                | "save"
                | "focus_pane"
                | "go_back"
                | "go_forward"
                | "markdown_preview"
                | "find"
                | "replace"
                | "terminal_copy"
                | "terminal_paste"
                | "terminal_beginning_of_line"
                | "terminal_end_of_line"
                | "terminal_delete_to_start"
                | "terminal_delete_to_end"
                | "terminal_delete_word"
                | "terminal_reverse_search"
                | "terminal_clear_screen"
                | "terminal_yank"
                | "connect_ssh"
        )
    }

    pub(super) fn single_shortcut_action(&self, keystroke: &gpui::Keystroke) -> Option<String> {
        for (action, chord) in &self.settings.shortcuts {
            // Chords with a space are prefix sequences ("Ctrl+B c") handled by
            // the prefix state machine, not single keystrokes. An empty chord
            // is an action the profile left unbound (a new default whose key
            // was already taken).
            if chord.is_empty() || chord.contains(' ') || !Self::is_shortcut_action(action) {
                continue;
            }
            if chord_matches(chord, keystroke) {
                return Some(action.clone());
            }
        }
        // A focused terminal treats every bare Ctrl+letter (including the old
        // Ctrl+K palette default) as a readline chord, which made the command
        // palette unreachable from the place it is most used. Ctrl+Shift+P is
        // the documented chord and always reaches the palette.
        if keystroke.modifiers.control
            && keystroke.modifiers.shift
            && !keystroke.modifiers.alt
            && keystroke.key.eq_ignore_ascii_case("p")
        {
            return Some("palette".to_string());
        }
        None
    }

    pub(super) fn execute_shortcut(
        &mut self,
        action: &str,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(action, "find" | "replace")
            && self.active_file().is_some_and(|file| file.diff.is_some())
        {
            return;
        }
        if let Some(command) = TerminalCommand::from_shortcut(action) {
            if let Some((_, pane_id)) = self.active_ids()
                && let Some(pane) = self.panes.get(&pane_id)
            {
                pane.view.update(cx, |view, cx| {
                    view.execute_command(command, keystroke, cx);
                });
            }
            cx.notify();
            return;
        }
        match action {
            "new_window" => {
                if let Err(error) = self.open_local_window(cx) {
                    self.error = Some(error);
                }
            }
            "new_tab" => {
                self.spawn_local_tab(window, cx);
            }
            "split_right" => self.split_active(SplitDirection::Row, window, cx),
            "split_down" => self.split_active(SplitDirection::Column, window, cx),
            "close_pane" => {
                if let Some((_, pane_id)) = self.active_ids() {
                    self.close_pane(&pane_id, cx);
                }
            }
            "next_tab" => self.next_tab(true, window, cx),
            "prev_tab" => self.next_tab(false, window, cx),
            "toggle_sidebar" => self.sidebar_open = !self.sidebar_open,
            "toggle_dock" => self.toggle_dock_visible(cx),
            "palette" | "quick_open" => self.open_palette(window, cx),
            "save" => self.save_open_file(false, cx),
            "focus_pane" => self.focus_next_pane(true, window, cx),
            "go_back" => self.navigate_back(cx),
            "go_forward" => self.navigate_forward(cx),
            "markdown_preview" => self.toggle_markdown_preview(cx),
            "find" => self.open_find(false, window, cx),
            "replace" => self.open_find(true, window, cx),
            "connect_ssh" => self.open_ssh_picker(cx),
            _ => {}
        }
        cx.notify();
    }
}
