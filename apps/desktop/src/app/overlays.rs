//! Dialog lifetime, focus restoration and the inline palette exception.
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::DeckApp;
use crate::i18n::tr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Overlay {
    Settings,
    Palette,
    AddWorkspace,
    SshForm,
    Prompt,
}

impl Overlay {
    pub(super) fn uses_dialog(self) -> bool {
        !matches!(self, Self::Palette)
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::Overlay;
    use crate::app::settings::{SETTINGS_PAGE_COUNT, settings_page_shortcut};

    #[test]
    fn the_command_palette_is_inline_while_dialogs_keep_the_dialog_layer() {
        assert!(!Overlay::Palette.uses_dialog());
        assert!(Overlay::Settings.uses_dialog());
        assert!(Overlay::AddWorkspace.uses_dialog());
        assert!(Overlay::SshForm.uses_dialog());
        assert!(Overlay::Prompt.uses_dialog());
    }

    #[test]
    fn settings_page_shortcuts_use_ctrl_digits() {
        let stroke = |key: &str, control: bool, shift: bool| gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control,
                shift,
                ..Default::default()
            },
            key: key.to_string(),
            key_char: None,
        };
        for index in 0..SETTINGS_PAGE_COUNT {
            assert_eq!(
                settings_page_shortcut(&stroke(&(index + 1).to_string(), true, false)),
                Some(index)
            );
        }
        assert_eq!(settings_page_shortcut(&stroke("9", true, false)), None);
        assert_eq!(settings_page_shortcut(&stroke("0", true, false)), None);
        assert_eq!(settings_page_shortcut(&stroke("1", false, false)), None);
        assert_eq!(settings_page_shortcut(&stroke("1", true, true)), None);
    }
}

fn overlay_title(overlay: Overlay) -> SharedString {
    match overlay {
        Overlay::Settings => tr("设置").into(),
        Overlay::Palette => SharedString::default(),
        Overlay::AddWorkspace => tr("新建工作区").into(),
        Overlay::SshForm => tr("连接 SSH").into(),
        Overlay::Prompt => SharedString::default(),
    }
}

fn overlay_width(overlay: Overlay) -> f32 {
    match overlay {
        Overlay::Settings => 900.0,
        Overlay::Palette => 560.0,
        Overlay::AddWorkspace => 560.0,
        Overlay::SshForm => 520.0,
        Overlay::Prompt => 520.0,
    }
}

/// The body of a shell overlay's dialog.
///
/// The dialog layer paints the scrim and the surface; this entity renders the
/// card itself. It observes the app, so a change to the overlay's state
/// (picker results, connection errors, a validation message) repaints the
/// card without rebuilding the whole window. Rendering goes back through
/// [`DeckApp::overlay_card`], which keeps every card's `cx.listener` wiring
/// and its state in one place.
struct OverlayContent {
    app: WeakEntity<DeckApp>,
    overlay: Overlay,
    /// Dropped with the card; the dialog layer owns one card per overlay.
    _observed: Option<Subscription>,
}

impl OverlayContent {
    fn new(app: WeakEntity<DeckApp>, overlay: Overlay, cx: &mut Context<Self>) -> Self {
        let observed = app
            .upgrade()
            .map(|app| cx.observe(&app, |_, _, cx| cx.notify()));
        Self {
            app,
            overlay,
            _observed: observed,
        }
    }
}

impl Render for OverlayContent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay;
        self.app
            .update(cx, |this, cx| this.overlay_card(overlay, window, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl DeckApp {
    pub(super) fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.open = false;
        self.reset_settings_keyboard_state();
        self.settings.recording_shortcut = None;
        if self.palette.open {
            // The entity stays mounted only to paint its exit transition;
            // input stops here and `focus_active_tab` below moves focus away.
            self.palette.open = false;
        }
        self.reset_palette_path();
        self.workspace_picker = None;
        self.prompt = None;
        self._prompt_sub = None;
        self.dismiss_ssh(cx);
        // Only close a dialog when one of ours was open: `close_overlays` also
        // runs before every command, and must not dismiss a confirmation
        // dialog that has nothing to do with the shell's overlays.
        if self.shell_overlay.take().is_some_and(Overlay::uses_dialog) {
            window.close_dialog(cx);
        }
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    pub(super) fn any_overlay_open(&self) -> bool {
        self.settings.open
            || self.palette_active()
            || self.workspace_picker.is_some()
            || self.ssh_form.is_some()
            || self.prompt.is_some()
    }

    /// Show a shell overlay in gpui-kit's `Dialog`. The dialog layer owns the
    /// scrim, the surface and the keyboard, so the shell only supplies the
    /// card through [`OverlayContent`].
    pub(super) fn show_overlay(
        &mut self,
        overlay: Overlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .shell_overlay
            .replace(overlay)
            .is_some_and(Overlay::uses_dialog)
        {
            window.close_dialog(cx);
        }
        if !overlay.uses_dialog() {
            cx.notify();
            return;
        }
        let weak = cx.entity().downgrade();
        let content = cx.new(|cx| OverlayContent::new(weak.clone(), overlay, cx));
        let close = weak;
        let width = overlay_width(overlay);
        let title = match overlay {
            Overlay::Prompt => self
                .prompt
                .as_ref()
                .map(|prompt| prompt.title.clone())
                .unwrap_or_default(),
            _ => overlay_title(overlay),
        };
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = close.clone();
            let dialog = match overlay {
                Overlay::Palette => dialog.close_button(false),
                _ => dialog.title(title.clone()),
            };
            dialog
                .w(px(width))
                .centered()
                // Enter belongs to the field that has focus (the add-workspace
                // path, a prompt's name, the palette's command). A dialog-level
                // confirm would close the dialog before that field sees it.
                .on_ok(|_, _, _| false)
                .on_close(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.overlay_dismissed(overlay, window, cx);
                    });
                })
                .child(content.clone())
        });
    }

    /// The dialog closed itself (Esc, backdrop or its close button). Drop the
    /// state that kept it open; the dialog layer already removed the surface.
    fn overlay_dismissed(&mut self, overlay: Overlay, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell_overlay == Some(overlay) {
            self.shell_overlay = None;
        }
        match overlay {
            Overlay::Settings => {
                self.settings.open = false;
                self.reset_settings_keyboard_state();
                self.settings.recording_shortcut = None;
            }
            Overlay::Palette => {
                self.drop_palette();
            }
            Overlay::AddWorkspace => {
                self.workspace_picker = None;
            }
            Overlay::SshForm => {
                self.dismiss_ssh(cx);
                if self.workspace_picker.is_some() {
                    cx.defer_in(window, |this, window, cx| this.return_to_picker(window, cx));
                    return;
                }
            }
            Overlay::Prompt => {
                self.prompt = None;
                self._prompt_sub = None;
            }
        }
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    /// The card for `overlay`, built in this app's own update context so the
    /// card's `cx.listener` handlers and its state stay where they were.
    fn overlay_card(
        &self,
        overlay: Overlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match overlay {
            Overlay::Settings => self.settings_card(cx).into_any_element(),
            Overlay::Palette => self.palette_card(window, cx),
            Overlay::AddWorkspace => self.add_workspace_card(cx),
            Overlay::SshForm => self.ssh_form_card(window, cx),
            Overlay::Prompt => self.prompt_card(cx),
        }
    }
}
