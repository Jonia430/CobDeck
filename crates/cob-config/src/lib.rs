//! User settings: language, theme, editor/terminal font size, disabled agents,
//! custom agent definitions and shortcut overrides.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cob_agent::{AgentDefinition, normalize_list};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    Zh,
}

/// Built-in color themes. The palette itself lives in the desktop crate so the
/// settings layer stays free of rendering dependencies; this is only the
/// durable identifier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    /// The built-in palette; its key is the product slug.
    #[default]
    #[serde(rename = "cobdeck", alias = "hive")]
    CobDeck,
    CatppuccinMocha,
    TokyoNight,
    Nord,
    Dracula,
    GruvboxDark,
    RosePine,
    SolarizedDark,
    Kanagawa,
    Vesper,
    CatppuccinLatte,
    SolarizedLight,
    GruvboxLight,
    OneLight,
}

impl Theme {
    pub const ALL: [Self; 14] = [
        Self::CobDeck,
        Self::CatppuccinMocha,
        Self::TokyoNight,
        Self::Nord,
        Self::Dracula,
        Self::GruvboxDark,
        Self::RosePine,
        Self::SolarizedDark,
        Self::Kanagawa,
        Self::Vesper,
        Self::CatppuccinLatte,
        Self::SolarizedLight,
        Self::GruvboxLight,
        Self::OneLight,
    ];

    /// Stable key used by `settings.json`. Kept in sync with the serde rename.
    pub fn key(self) -> &'static str {
        match self {
            Self::CobDeck => cob_brand::SLUG,
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::TokyoNight => "tokyo-night",
            Self::Nord => "nord",
            Self::Dracula => "dracula",
            Self::GruvboxDark => "gruvbox-dark",
            Self::RosePine => "rose-pine",
            Self::SolarizedDark => "solarized-dark",
            Self::Kanagawa => "kanagawa",
            Self::Vesper => "vesper",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::SolarizedLight => "solarized-light",
            Self::GruvboxLight => "gruvbox-light",
            Self::OneLight => "one-light",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        // Settings written before the rename used the old product slug for the
        // default palette; keep loading them as the same theme.
        if key == cob_brand::LEGACY_SLUG {
            return Some(Self::CobDeck);
        }
        Self::ALL.into_iter().find(|theme| theme.key() == key)
    }
}

/// The shell prompt theme. `System` leaves the user's own prompt alone; every
/// other variant selects a bundled Starship preset. The presets are copied
/// verbatim from Starship's `docs/public/presets/toml` directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShellPrompt {
    /// Keep the shell's own prompt.
    #[serde(rename = "system")]
    System,
    /// Starship's default layout with Nerd Font symbols.
    #[serde(rename = "classic")]
    #[default]
    StarshipClassic,
    /// The official `pure-preset` two-line layout.
    #[serde(rename = "minimal")]
    StarshipMinimal,
    #[serde(rename = "pastel")]
    StarshipPastel,
    #[serde(rename = "tokyo-night")]
    StarshipTokyoNight,
    #[serde(rename = "gruvbox")]
    StarshipGruvbox,
    #[serde(rename = "catppuccin")]
    StarshipCatppuccin,
    #[serde(rename = "mono")]
    StarshipMono,
}

impl ShellPrompt {
    pub const ALL: [Self; 8] = [
        Self::System,
        Self::StarshipClassic,
        Self::StarshipMinimal,
        Self::StarshipPastel,
        Self::StarshipTokyoNight,
        Self::StarshipGruvbox,
        Self::StarshipCatppuccin,
        Self::StarshipMono,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::StarshipClassic => "classic",
            Self::StarshipMinimal => "minimal",
            Self::StarshipPastel => "pastel",
            Self::StarshipTokyoNight => "tokyo-night",
            Self::StarshipGruvbox => "gruvbox",
            Self::StarshipCatppuccin => "catppuccin",
            Self::StarshipMono => "mono",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        // Settings written by the first bundled build used the official preset
        // names; map them onto the variant that now stores that exact preset.
        match key {
            "pastel-powerline" => Some(Self::StarshipPastel),
            "gruvbox-rainbow" => Some(Self::StarshipGruvbox),
            "catppuccin-powerline" => Some(Self::StarshipCatppuccin),
            "pure" | "pure-preset" => Some(Self::StarshipMinimal),
            "nerd-font" | "nerd-font-symbols" | "starship-default" => Some(Self::StarshipClassic),
            "plain-text" | "plain-text-symbols" | "no-nerd-font" => Some(Self::StarshipMono),
            // Not exposed in the compact dropdown; keep old settings usable.
            "bracketed" | "bracketed-segments" | "jetpack" => Some(Self::StarshipClassic),
            _ => Self::ALL.into_iter().find(|prompt| prompt.key() == key),
        }
    }
}

/// Unknown prompt names keep the default rather than invalidating the whole
/// settings file.
fn deserialize_shell_prompt<'de, D>(deserializer: D) -> Result<ShellPrompt, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value
        .as_deref()
        .and_then(ShellPrompt::from_key)
        .unwrap_or_default())
}

/// Unknown or malformed theme names fall back to the default instead of
/// invalidating the whole settings file (an old build may not know a newer
/// theme).
fn deserialize_theme<'de, D>(deserializer: D) -> Result<Theme, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value
        .as_deref()
        .and_then(Theme::from_key)
        .unwrap_or_default())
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
    #[serde(default, deserialize_with = "deserialize_theme")]
    pub theme: Theme,
    #[serde(default, deserialize_with = "deserialize_shell_prompt")]
    pub shell_prompt: ShellPrompt,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default)]
    pub disabled_agents: Vec<String>,
    /// Extra gitignore-style patterns hidden from FILES and file search.
    #[serde(default)]
    pub exclude: Vec<String>,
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
    /// Save SSH profiles after a successful connection. Passwords and key
    /// passphrases are encrypted by the platform before they reach disk.
    #[serde(default = "default_remember_ssh")]
    pub remember_ssh_sessions: bool,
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

fn default_remember_ssh() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: Language::En,
            theme: Theme::CobDeck,
            shell_prompt: ShellPrompt::StarshipClassic,
            font_size: default_font_size(),
            disabled_agents: Vec::new(),
            exclude: Vec::new(),
            agents: Vec::new(),
            shortcuts: default_shortcuts(),
            window_width: None,
            window_height: None,
            sidebar_width: default_sidebar_width(),
            editor_width: default_editor_width(),
            dock_width: default_dock_width(),
            remember_ssh_sessions: default_remember_ssh(),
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
        self.exclude = self
            .exclude
            .drain(..)
            .map(|pattern| pattern.trim().to_string())
            .filter(|pattern| !pattern.is_empty())
            .collect();
        self.exclude.sort();
        self.exclude.dedup();
        if self.shortcuts.is_empty() {
            self.shortcuts = default_shortcuts();
        } else {
            // Actions added in later versions get their default chord without
            // touching chords the user has customised.
            for (action, chord) in default_shortcuts() {
                self.shortcuts.entry(action).or_insert(chord);
            }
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
        ("go_back", "Alt+Left"),
        ("go_forward", "Alt+Right"),
        ("markdown_preview", "Ctrl+Shift+V"),
        ("find", "Ctrl+F"),
        ("replace", "Ctrl+H"),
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
    use cob_agent::AgentDefinition;

    #[test]
    fn defaults_are_normalized() {
        let settings = AppSettings::default().normalize();
        assert_eq!(settings.theme, Theme::CobDeck);
        assert_eq!(settings.shell_prompt, ShellPrompt::StarshipClassic);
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
    fn settings_with_old_shortcut_map_get_new_actions() {
        // A settings.json written before go_back/go_forward existed must still
        // gain them, without changing the chords the user already has.
        let mut shortcuts = default_shortcuts();
        shortcuts.remove("go_back");
        shortcuts.remove("go_forward");
        shortcuts.insert("save".to_string(), "Ctrl+Shift+S".to_string());
        let settings = AppSettings {
            shortcuts,
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(
            settings.shortcuts.get("go_back"),
            Some(&"Alt+Left".to_string())
        );
        assert_eq!(
            settings.shortcuts.get("go_forward"),
            Some(&"Alt+Right".to_string())
        );
        assert_eq!(
            settings.shortcuts.get("save"),
            Some(&"Ctrl+Shift+S".to_string())
        );
    }

    #[test]
    fn old_settings_get_layout_defaults() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"language":"zh","font_size":15.0}"#).unwrap();
        assert_eq!(settings.theme, Theme::CobDeck);
        assert_eq!(settings.shell_prompt, ShellPrompt::StarshipClassic);
        assert_eq!(settings.sidebar_width, 248.0);
        assert_eq!(settings.editor_width, 580.0);
        assert_eq!(settings.dock_width, 288.0);
        assert!(settings.remember_ssh_sessions);
        let normalized = settings.normalize();
        assert!(!normalized.shortcuts.is_empty());
    }

    #[test]
    fn theme_roundtrip_and_unknown_fallback() {
        let settings: AppSettings = serde_json::from_str(r#"{"theme":"tokyo-night"}"#).unwrap();
        assert_eq!(settings.theme, Theme::TokyoNight);
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("tokyo-night"));

        // A theme written by a newer build must not invalidate every other
        // preference in this file.
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"some-future-theme","font_size":18.0}"#).unwrap();
        assert_eq!(settings.theme, Theme::CobDeck);
        assert_eq!(settings.font_size, 18.0);
    }

    #[test]
    fn legacy_theme_key_still_loads() {
        let settings: AppSettings = serde_json::from_str(r#"{"theme":"hive"}"#).unwrap();
        assert_eq!(settings.theme, Theme::CobDeck);
    }

    #[test]
    fn every_theme_key_matches_its_serde_name() {
        for theme in Theme::ALL {
            let json = serde_json::to_string(&theme).unwrap();
            assert_eq!(json, format!("\"{}\"", theme.key()));
            assert_eq!(Theme::from_key(theme.key()), Some(theme));
            assert_eq!(
                serde_json::from_str::<Theme>(&json).unwrap(),
                theme,
                "serde and key() disagree for {json}"
            );
        }
    }

    #[test]
    fn shell_prompt_roundtrip_and_unknown_fallback() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"shell_prompt":"tokyo-night"}"#).unwrap();
        assert_eq!(settings.shell_prompt, ShellPrompt::StarshipTokyoNight);
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("tokyo-night"));

        let future: AppSettings =
            serde_json::from_str(r#"{"shell_prompt":"some-future-prompt"}"#).unwrap();
        assert_eq!(future.shell_prompt, ShellPrompt::StarshipClassic);
    }

    #[test]
    fn every_prompt_key_matches_its_serde_name() {
        for prompt in ShellPrompt::ALL {
            let json = serde_json::to_string(&prompt).unwrap();
            assert_eq!(json, format!("\"{}\"", prompt.key()));
            assert_eq!(ShellPrompt::from_key(prompt.key()), Some(prompt));
            assert_eq!(serde_json::from_str::<ShellPrompt>(&json).unwrap(), prompt);
        }
        assert_eq!(
            ShellPrompt::from_key("pastel-powerline"),
            Some(ShellPrompt::StarshipPastel)
        );
        assert_eq!(
            ShellPrompt::from_key("bracketed-segments"),
            Some(ShellPrompt::StarshipClassic)
        );
        assert_eq!(
            ShellPrompt::from_key("plain-text-symbols"),
            Some(ShellPrompt::StarshipMono)
        );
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
        let dir = std::env::temp_dir().join(format!("cob-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut settings = AppSettings {
            language: Language::Zh,
            theme: Theme::Nord,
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
        assert_eq!(loaded.theme, Theme::Nord);
        assert_eq!(loaded.font_size, 16.0);
        assert_eq!(loaded.agents.len(), 1);
        assert!(loaded.disabled("codex"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_settings_are_backed_up() {
        let dir = std::env::temp_dir().join(format!("cob-config-bad-{}", std::process::id()));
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
