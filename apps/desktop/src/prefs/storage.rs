//! Convert the preferences file to normalized runtime settings and back.
//! The defaults marker only controls one-time product migrations.

use std::io;
use std::path::{Path, PathBuf};

use super::{
    PREFERENCES_DEFAULTS_VERSION, PersistedPrefs, Prefs, migrate_persisted_defaults,
    migrate_terminal_selection, normalize_shortcuts, normalize_terminal_title_buttons,
};

/// Only a successful initial read, first run or completed recovery enables
/// writes. Defaults from a transient I/O error must never replace the original.
pub(super) struct PreferenceFile(Option<PathBuf>);

impl PreferenceFile {
    pub(super) fn open(path: PathBuf) -> (Self, Prefs) {
        match load(&path) {
            Ok(prefs) => (Self(Some(path)), prefs),
            Err(error) => {
                log::warn!(
                    "cannot load or preserve {}, preferences will remain in memory: {error}",
                    path.display()
                );
                (Self(None), Prefs::default())
            }
        }
    }

    pub(super) fn save(&self, prefs: &Prefs) -> io::Result<()> {
        if let Some(path) = &self.0 {
            let bytes = serde_json::to_vec_pretty(&PersistedPrefs::from(prefs))?;
            cob_persist::write_atomic(path, &bytes)?;
        }
        Ok(())
    }
}

fn load(path: &Path) -> io::Result<Prefs> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Prefs::default()),
        Err(error) => return Err(error),
    };
    match serde_json::from_slice::<PersistedPrefs>(&bytes) {
        Ok(persisted) => Ok(persisted.into()),
        Err(_) => {
            let backup = cob_persist::move_aside(path)?;
            log::warn!("invalid preferences moved to {}", backup.display());
            Ok(Prefs::default())
        }
    }
}

impl From<PersistedPrefs> for Prefs {
    fn from(mut persisted: PersistedPrefs) -> Self {
        migrate_persisted_defaults(&mut persisted);
        let terminal_selection =
            migrate_terminal_selection(persisted.terminal_selection, persisted.copy_on_select);
        let mut prefs = Prefs {
            theme: crate::theme::normalize_id(&persisted.theme).into(),
            corner_radius: persisted.corner_radius,
            terminal_font_size: persisted.terminal_font_size,
            terminal_font_family: persisted.terminal_font_family,
            ui_font_family: persisted.ui_font_family,
            ui_font_size: persisted.ui_font_size,
            code_font_size: persisted.code_font_size,
            diff_mode: persisted.diff_mode,
            auto_save: persisted.auto_save,
            preview_tabs: persisted.preview_tabs,
            cursor_navigation: persisted.cursor_navigation,
            terminal_selection,
            terminal_right_click: persisted.terminal_right_click,
            terminal_middle_click: persisted.terminal_middle_click,
            default_terminal_line_timestamps: persisted.default_terminal_line_timestamps,
            terminal_title_buttons: normalize_terminal_title_buttons(
                persisted.terminal_title_buttons,
            ),
            shortcuts: persisted.shortcuts,
            status_motion: persisted.status_motion,
            agent_notifications: persisted.agent_notifications,
            default_chat_agent: persisted.default_chat_agent,
            remember_ssh_sessions: persisted.remember_ssh_sessions,
            recent_current_host_only: persisted.recent_current_host_only,
            show_hidden_files: persisted.show_hidden_files,
            language: persisted.language,
            sidebar_workspaces_ratio: persisted.sidebar_workspaces_ratio,
            update_source: persisted.update_source,
            auto_check_updates: persisted.auto_check_updates,
            window_width: persisted
                .window_width
                .filter(|size| size.is_finite() && *size > 0.0),
            window_height: persisted
                .window_height
                .filter(|size| size.is_finite() && *size > 0.0),
            workspace_session_idle_days: persisted.workspace_session_idle_days,
        };
        prefs.normalize_values();
        normalize_shortcuts(&mut prefs.shortcuts);
        prefs
    }
}

impl From<&Prefs> for PersistedPrefs {
    fn from(prefs: &Prefs) -> Self {
        Self {
            defaults_version: PREFERENCES_DEFAULTS_VERSION,
            theme: prefs.theme.to_string(),
            corner_radius: prefs.corner_radius,
            terminal_font_size: prefs.terminal_font_size,
            terminal_font_family: prefs.terminal_font_family.clone(),
            ui_font_family: prefs.ui_font_family.clone(),
            ui_font_size: prefs.ui_font_size,
            code_font_size: prefs.code_font_size,
            diff_mode: prefs.diff_mode,
            auto_save: prefs.auto_save,
            preview_tabs: prefs.preview_tabs,
            cursor_navigation: prefs.cursor_navigation,
            copy_on_select: None,
            terminal_selection: Some(prefs.terminal_selection),
            terminal_right_click: prefs.terminal_right_click,
            terminal_middle_click: prefs.terminal_middle_click,
            default_terminal_line_timestamps: prefs.default_terminal_line_timestamps,
            terminal_title_buttons: prefs.terminal_title_buttons.clone(),
            shortcuts: prefs.shortcuts.clone(),
            status_motion: prefs.status_motion,
            agent_notifications: prefs.agent_notifications,
            default_chat_agent: prefs.default_chat_agent.clone(),
            remember_ssh_sessions: prefs.remember_ssh_sessions,
            recent_current_host_only: prefs.recent_current_host_only,
            show_hidden_files: prefs.show_hidden_files,
            language: prefs.language.clone(),
            sidebar_workspaces_ratio: prefs.sidebar_workspaces_ratio,
            update_source: prefs.update_source,
            auto_check_updates: prefs.auto_check_updates,
            window_width: prefs.window_width,
            window_height: prefs.window_height,
            workspace_session_idle_days: prefs.workspace_session_idle_days,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PREFERENCES_DEFAULTS_VERSION, PreferenceFile, Prefs, load};
    use cob_config::TerminalSelectionAction;
    use std::fs;

    #[test]
    fn malformed_preferences_survive_a_later_settings_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        fs::write(&path, b"{bad").unwrap();
        let (file, mut prefs) = PreferenceFile::open(path.clone());
        assert_eq!(prefs, Prefs::default());
        let backup = dir
            .path()
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_ne!(path, backup);
        prefs.terminal_font_size = 17.0;
        file.save(&prefs).unwrap();
        assert_eq!(load(&path).unwrap(), prefs);
        assert_eq!(fs::read(backup).unwrap(), b"{bad");
    }

    #[test]
    fn an_io_error_does_not_authorize_a_later_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        fs::create_dir(&path).unwrap();
        let (file, prefs) = PreferenceFile::open(path.clone());
        fs::remove_dir(&path).unwrap();
        fs::write(&path, b"original").unwrap();
        file.save(&prefs).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original");
    }

    #[test]
    fn legacy_preferences_round_trip_through_the_current_wire_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        assert_eq!(load(&path).unwrap(), Prefs::default());
        assert!(!path.exists());
        let legacy = br#"{
            "copy_on_select": false, "terminal_line_timestamps": true,
            "shortcuts": { "settings": "Ctrl+Shift+O", "palette": "Ctrl+F8" },
            "ui_font_size": 99.0, "window_width": -1.0, "window_height": 750.0,
            "language": "en", "terminal_title_buttons": ["close", "zoom", "close"]
        }"#;
        fs::write(&path, legacy).unwrap();
        let (file, prefs) = PreferenceFile::open(path.clone());
        assert_eq!(fs::read(&path).unwrap(), legacy);
        assert_eq!(prefs.terminal_selection, TerminalSelectionAction::KeepOnly);
        assert!(prefs.default_terminal_line_timestamps);
        assert_eq!(prefs.shortcuts["settings"], "Ctrl+,");
        assert_eq!(prefs.shortcuts["palette"], "Ctrl+F8");
        assert_eq!(prefs.ui_font_size, 22.0);
        assert_eq!(prefs.window_width, None);
        assert_eq!(prefs.window_height, Some(750.0));
        assert_eq!(prefs.language, "en");
        file.save(&prefs).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["defaults_version"], PREFERENCES_DEFAULTS_VERSION);
        assert!(saved.get("copy_on_select").is_none());
        assert!(saved.get("terminal_line_timestamps").is_none());
        assert_eq!(
            saved["terminal_title_buttons"],
            serde_json::json!(["zoom", "close"])
        );
        assert_eq!(load(&path).unwrap(), prefs);
    }
}
