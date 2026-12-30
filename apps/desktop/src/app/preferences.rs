//! Apply global preference changes to each window and its parked hosts.

use super::{DeckApp, HostState, PaneItem};
use crate::palette::terminal_palette;
use crate::prefs::{self, DiffViewMode, Prefs, TERMINAL_SHORTCUT_ACTIONS};
use gpui_kit::{Context, Subscription, px};

pub(super) fn subscribe(cx: &mut Context<DeckApp>) -> Subscription {
    // Observers may see several edits at once. Compare with what this window
    // last applied instead of publishing only the last edit's effects.
    let mut previous = cx.global::<Prefs>().clone();
    cx.observe_global::<Prefs>(move |this, cx| {
        let Some(changes) = PaneChanges::observe(&mut previous, cx.global::<Prefs>()) else {
            return;
        };
        this.apply_changes(changes, cx);
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PaneChanges {
    terminal_style: bool,
    terminal_shortcuts: bool,
    retention: Option<u32>,
    pin_previews: bool,
    diff_mode: Option<DiffViewMode>,
}

impl PaneChanges {
    /// None skips the window notification too. An empty change still redraws
    /// shell controls that read global preferences directly.
    fn observe(previous: &mut Prefs, next: &Prefs) -> Option<Self> {
        // Saved geometry is used only at launch.
        previous.window_width = next.window_width;
        previous.window_height = next.window_height;
        if *previous == *next {
            return None;
        }
        let changes = Self {
            terminal_style: previous.theme != next.theme
                || previous.terminal_font_size != next.terminal_font_size
                || previous.terminal_font_family != next.terminal_font_family
                || previous.terminal_selection != next.terminal_selection
                || previous.terminal_right_click != next.terminal_right_click
                || previous.terminal_middle_click != next.terminal_middle_click,
            terminal_shortcuts: TERMINAL_SHORTCUT_ACTIONS
                .iter()
                .any(|&action| previous.shortcuts.get(action) != next.shortcuts.get(action)),
            retention: (previous.workspace_session_idle_days != next.workspace_session_idle_days)
                .then_some(next.workspace_session_idle_days.max(1)),
            pin_previews: previous.preview_tabs && !next.preview_tabs,
            diff_mode: (previous.diff_mode != next.diff_mode).then_some(next.diff_mode),
        };
        previous.clone_from(next);
        Some(changes)
    }
}

impl DeckApp {
    pub(super) fn zoom_terminal(&mut self, step: f32, cx: &mut Context<Self>) {
        prefs::zoom_terminal(cx, step);
        self.apply_terminal_zoom(cx);
    }

    pub(super) fn reset_terminal_zoom(&mut self, cx: &mut Context<Self>) {
        prefs::reset_terminal_zoom(cx);
        self.apply_terminal_zoom(cx);
    }

    fn apply_terminal_zoom(&mut self, cx: &mut Context<Self>) {
        self.apply_changes(
            PaneChanges {
                terminal_style: true,
                ..Default::default()
            },
            cx,
        );
    }

    /// A newly installed host may have been hidden across several edits.
    pub(super) fn apply_prefs(&mut self, cx: &mut Context<Self>) {
        let prefs = cx.global::<Prefs>();
        self.apply_changes(
            PaneChanges {
                terminal_style: true,
                terminal_shortcuts: true,
                retention: Some(prefs.workspace_session_idle_days.max(1)),
                pin_previews: !prefs.preview_tabs,
                diff_mode: Some(prefs.diff_mode),
            },
            cx,
        );
    }

    fn apply_changes(&mut self, changes: PaneChanges, cx: &mut Context<Self>) {
        if changes.terminal_style || changes.terminal_shortcuts {
            let style = changes
                .terminal_style
                .then(|| (px(prefs::terminal_size(cx)), terminal_palette(cx)));
            for space in self.host.spaces.values() {
                for pane in space.panes.values().filter_map(PaneItem::terminal) {
                    pane.update(cx, |pane, cx| {
                        if changes.terminal_shortcuts {
                            pane.sync_shortcuts(cx);
                        }
                        if let Some((size, palette)) = style {
                            pane.set_style(size, palette, cx);
                        }
                    });
                }
            }
        }
        if changes.retention.is_some() || changes.pin_previews || changes.diff_mode.is_some() {
            let pinned = self.host.apply_shared_prefs(changes, cx);
            for slot in self.hosts.values_mut() {
                slot.state.apply_shared_prefs(changes, cx);
            }
            if pinned {
                self.persist_layouts(cx);
            }
        }
        cx.notify();
    }
}

impl HostState {
    /// Returns whether preview tabs became regular tabs and need saving.
    fn apply_shared_prefs(&mut self, changes: PaneChanges, cx: &mut Context<DeckApp>) -> bool {
        if let (Some(days), Some(tree)) = (changes.retention, &mut self.tree) {
            tree.retention(days);
        }
        let mut pinned = false;
        if changes.pin_previews || changes.diff_mode.is_some() {
            for space in self.spaces.values_mut() {
                if changes.pin_previews {
                    pinned |= space.preview_file_tab_id.take().is_some();
                    pinned |= space.preview_diff_tab_id.take().is_some();
                }
                if let Some(mode) = changes.diff_mode {
                    for pane in space.panes.values().filter_map(PaneItem::diff) {
                        pane.update(cx, |pane, cx| pane.sync_preference_mode(mode, cx));
                    }
                }
            }
        }
        pinned
    }
}

#[cfg(test)]
mod tests {
    use super::{DiffViewMode, PaneChanges, Prefs};

    #[test]
    fn geometry_is_silent_and_shell_changes_do_not_restyle_panes() {
        let mut previous = Prefs::default();
        let mut next = previous.clone();
        next.window_width = Some(1250.0);
        next.window_height = Some(720.0);
        assert_eq!(PaneChanges::observe(&mut previous, &next), None);
        next.shortcuts.insert("palette".into(), "Ctrl+F8".into());
        next.ui_font_size += 1.0;
        next.default_terminal_line_timestamps = true;
        assert_eq!(
            PaneChanges::observe(&mut previous, &next),
            Some(PaneChanges::default())
        );
        assert_eq!(previous, next);
    }

    #[test]
    fn terminal_resolver_and_style_have_separate_inputs() {
        let mut previous = Prefs::default();
        let mut next = previous.clone();
        next.shortcuts
            .insert("terminal_copy".into(), "Ctrl+F9".into());
        assert_eq!(
            PaneChanges::observe(&mut previous, &next),
            Some(PaneChanges {
                terminal_shortcuts: true,
                ..Default::default()
            })
        );
        for edit in [
            (|p: &mut Prefs| p.terminal_font_size += 1.0) as fn(&mut Prefs),
            |p| p.terminal_font_family = "Consolas".into(),
            |p| p.theme = "another-theme".into(),
            |p| p.terminal_selection = cob_config::TerminalSelectionAction::KeepOnly,
            |p| p.terminal_right_click = cob_config::TerminalRightClickAction::None,
            |p| p.terminal_middle_click = cob_config::TerminalMiddleClickAction::Paste,
        ] {
            edit(&mut next);
            assert_eq!(
                PaneChanges::observe(&mut previous, &next),
                Some(PaneChanges {
                    terminal_style: true,
                    ..Default::default()
                })
            );
        }
    }

    #[test]
    fn coalesced_changes_apply_once_in_each_observing_window() {
        let mut first = Prefs::default();
        let mut second = first.clone();
        let mut next = first.clone();
        next.preview_tabs = false;
        next.workspace_session_idle_days = 30;
        next.diff_mode = DiffViewMode::Unified;
        for previous in [&mut first, &mut second] {
            assert_eq!(
                PaneChanges::observe(previous, &next),
                Some(PaneChanges {
                    retention: Some(30),
                    pin_previews: true,
                    diff_mode: Some(DiffViewMode::Unified),
                    ..Default::default()
                })
            );
            assert_eq!(PaneChanges::observe(previous, &next), None);
        }
        next.preview_tabs = true;
        assert_eq!(
            PaneChanges::observe(&mut first, &next),
            Some(PaneChanges::default())
        );
    }
}
