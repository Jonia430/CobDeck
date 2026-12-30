//! Normalize the candidate before deciding which global side effects it needs.

use super::{
    DEFAULT_SIDEBAR_WORKSPACES_RATIO, MAX_SIDEBAR_WORKSPACES_RATIO, MIN_SIDEBAR_WORKSPACES_RATIO,
    Prefs, default_code_font_size, default_terminal_font_size, default_ui_font_size,
    normalize_corner_radius, normalize_shortcuts, normalize_workspace_session_idle_days,
};

pub(super) struct Update {
    pub(super) next: Prefs,
    pub(super) language_changed: bool,
    pub(super) theme_changed: bool,
}

impl Update {
    pub(super) fn prepare(current: &Prefs, edit: impl FnOnce(&mut Prefs)) -> Option<Self> {
        let mut next = current.clone();
        edit(&mut next);
        next.normalize_values();
        if next.shortcuts != current.shortcuts {
            normalize_shortcuts(&mut next.shortcuts);
        }
        if next == *current {
            return None;
        }

        // Keep this list in sync with the arguments to apply_theme. Terminal
        // typography and input settings are consumed by the panes themselves.
        Some(Self {
            language_changed: next.language != current.language,
            theme_changed: next.theme != current.theme
                || next.ui_font_family != current.ui_font_family
                || next.ui_font_size != current.ui_font_size
                || next.code_font_size != current.code_font_size
                || next.corner_radius.round() != current.corner_radius.round(),
            next,
        })
    }
}

fn bounded(value: f32, min: f32, max: f32, default: f32) -> f32 {
    if value.is_nan() {
        default
    } else {
        value.clamp(min, max)
    }
}

impl Prefs {
    pub(super) fn normalize_values(&mut self) {
        self.corner_radius = normalize_corner_radius(self.corner_radius);
        self.terminal_font_size = bounded(
            self.terminal_font_size,
            8.0,
            32.0,
            default_terminal_font_size(),
        );
        self.ui_font_size = bounded(self.ui_font_size, 11.0, 22.0, default_ui_font_size());
        self.code_font_size = bounded(self.code_font_size, 8.0, 32.0, default_code_font_size());
        self.sidebar_workspaces_ratio = bounded(
            self.sidebar_workspaces_ratio,
            MIN_SIDEBAR_WORKSPACES_RATIO,
            MAX_SIDEBAR_WORKSPACES_RATIO,
            DEFAULT_SIDEBAR_WORKSPACES_RATIO,
        );
        let language = crate::i18n::normalize(&self.language);
        if self.language != language {
            self.language = language.to_owned();
        }
        self.workspace_session_idle_days =
            normalize_workspace_session_idle_days(self.workspace_session_idle_days);
    }

    pub(super) fn set_window_size(&mut self, width: f32, height: f32) {
        if !width.is_finite() || width <= 0.0 || !height.is_finite() || height <= 0.0 {
            return;
        }
        if self
            .window_width
            .is_some_and(|saved| (saved - width).abs() <= 2.0)
            && self
                .window_height
                .is_some_and(|saved| (saved - height).abs() <= 2.0)
        {
            return;
        }
        self.window_width = Some(width);
        self.window_height = Some(height);
    }
}

#[cfg(test)]
mod tests {
    use super::{Prefs, Update};

    #[test]
    fn normalized_no_op_does_not_schedule_a_write_or_notification() {
        let prefs = Prefs::default();
        assert!(Update::prepare(&prefs, |_| {}).is_none());
        assert!(
            Update::prepare(&prefs, |p| {
                p.shortcuts
                    .insert("next_tab".into(), "Ctrl+ArrowRight".into());
                p.ui_font_size = f32::NAN;
                p.corner_radius = f32::NAN;
            })
            .is_none()
        );
        let max = Prefs {
            code_font_size: 32.0,
            ..prefs
        };
        assert!(Update::prepare(&max, |p| p.code_font_size = 36.0).is_none());
    }

    #[test]
    fn only_theme_inputs_reapply_chrome_and_only_locale_changes_set_language() {
        fn check(edit: fn(&mut Prefs), language: bool, theme: bool) {
            let update = Update::prepare(&Prefs::default(), edit).expect("changed preference");
            assert_eq!(
                (update.language_changed, update.theme_changed),
                (language, theme)
            );
        }
        check(|p| p.preview_tabs = !p.preview_tabs, false, false);
        check(
            |p| {
                p.shortcuts.insert("palette".into(), "Ctrl+F8".into());
            },
            false,
            false,
        );
        check(|p| p.terminal_font_size += 1.0, false, false);
        check(|p| p.terminal_font_family = "Consolas".into(), false, false);
        check(|p| p.ui_font_size += 1.0, false, true);
        check(|p| p.ui_font_family = "Segoe UI".into(), false, true);
        check(|p| p.code_font_size += 1.0, false, true);
        check(|p| p.corner_radius += 1.0, false, true);
        check(|p| p.theme = "another-theme".into(), false, true);
        check(|p| p.language = crate::i18n::EN.into(), true, false);
        check(
            |p| {
                p.language = crate::i18n::EN.into();
                p.ui_font_size += 1.0;
            },
            true,
            true,
        );
    }

    #[test]
    fn window_sizes_keep_the_two_pixel_tolerance_and_skip_appearance_work() {
        let first =
            Update::prepare(&Prefs::default(), |p| p.set_window_size(1234.0, 800.0)).unwrap();
        assert!(!first.language_changed && !first.theme_changed);
        for (w, h) in [(1236.0, 798.0), (0.0, 600.0), (1500.0, f32::NAN)] {
            assert!(Update::prepare(&first.next, |p| p.set_window_size(w, h)).is_none());
        }
        let changed = Update::prepare(&first.next, |p| p.set_window_size(1234.0, 805.0)).unwrap();
        assert_eq!(changed.next.window_height, Some(805.0));
        assert!(!changed.language_changed && !changed.theme_changed);
    }
}
