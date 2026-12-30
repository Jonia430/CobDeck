//! Focus-aware shortcut dispatch for one desktop window.
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::commands::{
    ActivateSelectedFile, CollapseFileSelection, CopySelectedFile, CutSelectedFile,
    DeleteSelectedFile, ExpandFileSelection, MoveFileSelectionDown, MoveFileSelectionUp,
    PasteSelectedFile, SelectAllFiles, UndoSelectedFile, app_shortcut_command,
};
use super::{DeckApp, PaneItem, Space, ToolKind};
use crate::diff_pane::OpenFind;
use crate::prefs::{self, Prefs};

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-c", CopySelectedFile, Some("Tree")),
        KeyBinding::new("ctrl-x", CutSelectedFile, Some("Tree")),
        KeyBinding::new("ctrl-v", PasteSelectedFile, Some("Tree")),
        KeyBinding::new("ctrl-z", UndoSelectedFile, Some("Tree")),
        KeyBinding::new("delete", DeleteSelectedFile, Some("Tree")),
        KeyBinding::new("up", MoveFileSelectionUp, Some("Tree")),
        KeyBinding::new("down", MoveFileSelectionDown, Some("Tree")),
        KeyBinding::new("left", CollapseFileSelection, Some("Tree")),
        KeyBinding::new("right", ExpandFileSelection, Some("Tree")),
        KeyBinding::new("enter", ActivateSelectedFile, Some("Tree")),
        // Settings controls own Enter (dropdowns, switches, buttons); the
        // enclosing dialog's Confirm binding must not swallow it.
        KeyBinding::new("enter", gpui_kit::NoAction, Some("SettingsCard")),
        KeyBinding::new("ctrl-a", SelectAllFiles, Some("Tree")),
        KeyBinding::new("ctrl-f", OpenFind, Some("FileDiff")),
        KeyBinding::new("f7", crate::diff_pane::NextChange, Some("FileDiff")),
        KeyBinding::new(
            "shift-f7",
            crate::diff_pane::PreviousChange,
            Some("FileDiff"),
        ),
    ]);
    cob_term_gpui::bind_terminal_keys(cx);
}

/// GPUI interceptors are process-wide. Each subscription only dispatches
/// keys from the window in which it was installed.
pub(super) fn subscribe(window: &Window, cx: &mut Context<DeckApp>) -> Subscription {
    let owner = window.window_handle().window_id();
    let shortcut_app = cx.entity().downgrade();
    cx.intercept_keystrokes(move |event, window, cx| {
        let event_window = window.window_handle().window_id();
        let _ = shortcut_app.update(cx, |this, cx| {
            if owner == event_window && this.intercept_shortcut(&event.keystroke, window, cx) {
                cx.stop_propagation();
            }
        });
    })
}

pub(super) fn shortcut_can_record(keystroke: &gpui_kit::Keystroke) -> bool {
    if keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform {
        return true;
    }
    let key = keystroke.key.to_ascii_lowercase();
    key.strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=24).contains(&number))
}

fn focused_editor_input(window: &Window) -> bool {
    window.context_stack().iter().any(|context| {
        context
            .get("mode")
            .is_some_and(|mode| mode.as_ref() == "editor")
    })
}

fn focused_markdown_editor(window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains("MarkdownEditor"))
}

impl DeckApp {
    pub(super) fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape"
            && (self.settings.open
                || self.workspace_picker.is_some()
                || self.ssh_form.is_some()
                || self.prompt.is_some())
        {
            if self.ssh_form.is_some() && self.workspace_picker.is_some() {
                self.return_to_picker(window, cx);
            } else {
                self.close_overlays(window, cx);
            }
            cx.stop_propagation();
        }
    }

    /// The application-level key interceptor runs before normal key routing.
    /// Keeping it as the only app-shortcut dispatcher means a rebound chord
    /// cannot leave its previous default active in GPUI's keymap.
    pub(super) fn intercept_shortcut(
        &mut self,
        keystroke: &gpui_kit::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.settings.open {
            return self.handle_settings_shortcut(keystroke, window, cx);
        }

        if self.tool_visible
            && self.tool_tab == ToolKind::Search
            && !self.any_overlay_open()
            && !window.has_active_dialog(cx)
            && keystroke.modifiers == Default::default()
            && let Some(space) = self.current_space()
            && space
                .search_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            && !space.search_input.read(cx).is_composing()
        {
            match keystroke.key.as_str() {
                "escape" => {
                    if space.search_input.read(cx).value().is_empty() {
                        self.toggle_files_search(window, cx);
                    } else {
                        space
                            .search_input
                            .update(cx, |state, cx| state.clean(window, cx));
                    }
                    return true;
                }
                "up" | "down" => {
                    if let Some(panel) = self.tool_panels.get(ToolKind::Search.index()) {
                        return panel.update(cx, |panel, cx| {
                            panel.move_search_selection(keystroke.key == "down", cx)
                        });
                    }
                }
                _ => {}
            }
        }
        let Some(action) = prefs::matching_app_shortcut(&cx.global::<Prefs>().shortcuts, keystroke)
        else {
            return false;
        };
        let action = action.to_string();
        if action == "save"
            && !focused_editor_input(window)
            && !self
                .current_space()
                .and_then(Space::active_pane)
                .is_some_and(PaneItem::is_file)
        {
            return false;
        }
        if action == "markdown_preview" && !focused_markdown_editor(window) {
            return false;
        }

        // The shortcut that opened an overlay may close it again. Every other
        // application shortcut yields to the focused dialog.
        if action == "palette" && self.palette_active() {
            self.close_overlays(window, cx);
            return true;
        }
        if action == "settings" && self.settings.open {
            self.close_overlays(window, cx);
            return true;
        }
        if self.any_overlay_open() || window.has_active_dialog(cx) {
            return false;
        }

        match action.as_str() {
            "palette" => self.open_palette(window, cx),
            "settings" => self.open_settings(window, cx),
            "zoom_in" => self.zoom_terminal(1.0, cx),
            "zoom_out" => self.zoom_terminal(-1.0, cx),
            "zoom_reset" => self.reset_terminal_zoom(cx),
            "toggle_line_timestamps" => {
                let pane_id = self
                    .current_space()
                    .and_then(Space::active_pane_id)
                    .map(str::to_string);
                if let Some(pane_id) = pane_id {
                    self.toggle_terminal_line_timestamps(&pane_id, cx);
                }
            }
            "save" => {
                self.save_active_editor(window, cx);
            }
            "markdown_preview" => {
                let Some(editor) = self
                    .current_space()
                    .and_then(Space::active_pane)
                    .and_then(|pane| pane.editor(cx))
                    .cloned()
                else {
                    return false;
                };
                editor.update(cx, |pane, cx| {
                    pane.toggle_markdown_preview(window, cx);
                });
            }
            _ => {
                let Some(command) = app_shortcut_command(&action) else {
                    return false;
                };
                self.run_command(command, window, cx);
            }
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod app_shortcut_tests {
    use super::shortcut_can_record;
    use crate::app::commands::{
        COMMANDS, Cmd, PALETTE_GROUPS, app_shortcut_command, command_text,
        palette_shortcut_keystroke,
    };
    use crate::app::relative_tab_index;
    use crate::prefs::Prefs;

    fn keystroke(control: bool, key: &str) -> gpui_kit::Keystroke {
        gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control,
                ..Default::default()
            },
            key: key.to_string(),
            key_char: None,
        }
    }

    #[test]
    fn every_global_shortcut_maps_to_its_shell_action() {
        assert_eq!(app_shortcut_command("new_tab"), Some(Cmd::NewTab));
        assert_eq!(app_shortcut_command("next_tab"), Some(Cmd::NextTab));
        assert_eq!(app_shortcut_command("prev_tab"), Some(Cmd::PrevTab));
        assert_eq!(app_shortcut_command("split_left"), Some(Cmd::SplitLeft));
        assert_eq!(
            app_shortcut_command("toggle_pane_zoom"),
            Some(Cmd::TogglePaneZoom)
        );
        assert_eq!(
            app_shortcut_command("open_pane_workspace"),
            Some(Cmd::OpenPaneWorkspace)
        );
        assert_eq!(app_shortcut_command("refresh"), Some(Cmd::Refresh));
        assert_eq!(app_shortcut_command("save"), None);
    }

    #[test]
    fn tab_switching_wraps_in_both_directions() {
        assert_eq!(relative_tab_index(0, 3, true), 1);
        assert_eq!(relative_tab_index(2, 3, true), 0);
        assert_eq!(relative_tab_index(0, 3, false), 2);
        assert_eq!(relative_tab_index(1, 3, false), 0);
    }

    #[test]
    fn recording_accepts_modified_chords_and_function_keys() {
        assert!(shortcut_can_record(&keystroke(true, "p")));
        assert!(shortcut_can_record(&keystroke(false, "f8")));
        assert!(
            !shortcut_can_record(&keystroke(false, "a")),
            "bare printable keys stay available to the focused surface"
        );
    }

    #[test]
    fn command_palette_omits_left_and_up_splits_and_shows_shortcuts() {
        assert!(!COMMANDS.contains(&Cmd::SplitLeft));
        assert!(!COMMANDS.contains(&Cmd::SplitUp));
        assert!(COMMANDS.contains(&Cmd::SplitRight));
        assert!(COMMANDS.contains(&Cmd::SplitDown));

        let prefs = Prefs::default();
        let (new_tab_label, new_tab_hint) = command_text(Cmd::NewTab, &prefs);
        assert!(!new_tab_label.is_empty());
        assert_eq!(new_tab_hint, "Ctrl+Shift+T");
        assert_eq!(command_text(Cmd::SplitRight, &prefs).1, "Ctrl+Shift+→");
    }

    #[test]
    fn command_palette_groups_cover_every_command_once() {
        let grouped = PALETTE_GROUPS
            .iter()
            .flat_map(|group| group.commands().iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(grouped.len(), COMMANDS.len());
        for command in COMMANDS {
            assert_eq!(
                grouped
                    .iter()
                    .filter(|grouped_command| *grouped_command == command)
                    .count(),
                1,
                "{command:?} must appear in exactly one palette group"
            );
        }
    }

    #[test]
    fn palette_shortcut_strings_become_native_kbd_keystrokes() {
        let split = palette_shortcut_keystroke("Ctrl+Alt+Shift+→").unwrap();
        assert!(split.modifiers.control);
        assert!(split.modifiers.alt);
        assert!(split.modifiers.shift);
        assert_eq!(split.key, "right");

        let settings = palette_shortcut_keystroke("Ctrl+,").unwrap();
        assert!(settings.modifiers.control);
        assert_eq!(settings.key, ",");
    }
}
