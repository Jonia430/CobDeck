//! User settings: language, editor/terminal font size, disabled agents, custom
//! agent definitions and shortcut overrides.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use hive_agent::{AgentDefinition, normalize_list};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    Zh,
}

impl Language {
    pub fn label(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Zh => "中文",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub language: Language,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default)]
    pub disabled_agents: Vec<String>,
    #[serde(default)]
    pub agents: Vec<AgentDefinition>,
    #[serde(default)]
    pub shortcuts: BTreeMap<String, String>,
    #[serde(default)]
    pub window_width: Option<f32>,
    #[serde(default)]
    pub window_height: Option<f32>,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default = "default_editor_width")]
    pub editor_width: f32,
    #[serde(default = "default_dock_width")]
    pub dock_width: f32,
}

fn default_font_size() -> f32 {
    14.0
}

fn default_sidebar_width() -> f32 {
    248.0
}

fn default_editor_width() -> f32 {
    580.0
}

fn default_dock_width() -> f32 {
    288.0
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: Language::En,
            font_size: default_font_size(),
            disabled_agents: Vec::new(),
            agents: Vec::new(),
            shortcuts: default_shortcuts(),
            window_width: None,
            window_height: None,
            sidebar_width: default_sidebar_width(),
            editor_width: default_editor_width(),
            dock_width: default_dock_width(),
        }
    }
}

impl AppSettings {
    pub fn normalize(mut self) -> Self {
        self.font_size = self.font_size.clamp(10.0, 22.0);
        self.window_width = self.window_width.map(|width| width.clamp(760.0, 3840.0));
        self.window_height = self.window_height.map(|height| height.clamp(480.0, 2160.0));
        self.sidebar_width = self.sidebar_width.clamp(200.0, 360.0);
        self.editor_width = self.editor_width.clamp(320.0, 1200.0);
        self.dock_width = self.dock_width.clamp(240.0, 560.0);
        self.agents = normalize_list(self.agents);
        self.disabled_agents.sort();
        self.disabled_agents.dedup();
        if self.shortcuts.is_empty() {
            self.shortcuts = default_shortcuts();
        }
        self
    }

    pub fn disabled(&self, id: &str) -> bool {
        self.disabled_agents.iter().any(|disabled| disabled == id)
    }

    pub fn set_disabled(&mut self, id: &str, disabled: bool) {
        if disabled {
            if !self.disabled(id) {
                self.disabled_agents.push(id.to_string());
                self.disabled_agents.sort();
            }
        } else {
            self.disabled_agents.retain(|existing| existing != id);
        }
    }

    pub fn load_or_default(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(settings) => settings.normalize(),
            Err(error) => {
                let backup = path.with_file_name(format!("settings.json.broken-{}", now_secs()));
                let _ = fs::rename(path, &backup);
                log::warn!(
                    "settings were invalid ({error}); moved to {}",
                    backup.display()
                );
                Self::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let text = serde_json::to_string_pretty(&self.clone().normalize())
            .map_err(|error| error.to_string())?;
        let temp = path.with_extension("json.tmp");
        fs::write(&temp, text).map_err(|error| error.to_string())?;
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&temp, path).map_err(|error| error.to_string())
    }
}

pub fn settings_path(state_path: &Path) -> PathBuf {
    state_path.with_file_name("settings.json")
}

pub fn default_shortcuts() -> BTreeMap<String, String> {
    [
        ("palette", "Ctrl+K"),
        ("quick_open", "Ctrl+P"),
        ("toggle_sidebar", "Ctrl+Shift+B"),
        ("toggle_dock", "Ctrl+Shift+E"),
        ("save", "Ctrl+S"),
        ("split_right", "Ctrl+B %"),
        ("split_down", "Ctrl+B \""),
        ("close_pane", "Ctrl+B x"),
        ("new_tab", "Ctrl+B c"),
        ("next_tab", "Ctrl+B n"),
        ("prev_tab", "Ctrl+B p"),
        ("focus_pane", "Ctrl+B ↑/↓"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_agent::AgentDefinition;

    #[test]
    fn defaults_are_normalized() {
        let settings = AppSettings::default().normalize();
        assert_eq!(settings.font_size, 14.0);
        assert_eq!(settings.sidebar_width, 248.0);
        assert_eq!(settings.editor_width, 580.0);
        assert_eq!(settings.dock_width, 288.0);
        assert!(!settings.shortcuts.is_empty());

        let clamped = AppSettings {
            sidebar_width: 10.0,
            editor_width: 5000.0,
            dock_width: 10.0,
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(clamped.sidebar_width, 200.0);
        assert_eq!(clamped.editor_width, 1200.0);
        assert_eq!(clamped.dock_width, 240.0);
    }

    #[test]
    fn old_settings_get_layout_defaults() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"language":"zh","font_size":15.0}"#).unwrap();
        assert_eq!(settings.sidebar_width, 248.0);
        assert_eq!(settings.editor_width, 580.0);
        assert_eq!(settings.dock_width, 288.0);
        let normalized = settings.normalize();
        assert!(!normalized.shortcuts.is_empty());
    }

    #[test]
    fn disabled_roundtrip() {
        let mut settings = AppSettings::default();
        settings.set_disabled("codex", true);
        assert!(settings.disabled("codex"));
        settings.set_disabled("codex", false);
        assert!(!settings.disabled("codex"));
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("hive-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut settings = AppSettings {
            language: Language::Zh,
            font_size: 16.0,
            ..AppSettings::default()
        };
        settings
            .agents
            .push(AgentDefinition::new("mine", "Mine", "mine"));
        settings.set_disabled("codex", true);
        settings.save(&path).unwrap();
        let loaded = AppSettings::load_or_default(&path);
        assert_eq!(loaded.language, Language::Zh);
        assert_eq!(loaded.font_size, 16.0);
        assert_eq!(loaded.agents.len(), 1);
        assert!(loaded.disabled("codex"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_settings_are_backed_up() {
        let dir = std::env::temp_dir().join(format!("hive-config-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, "{oops").unwrap();
        let loaded = AppSettings::load_or_default(&path);
        assert_eq!(loaded.font_size, 14.0);
        assert!(
            dir.read_dir()
                .unwrap()
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().contains("broken"))
        );
        let _ = fs::remove_dir_all(dir);
    }
}
