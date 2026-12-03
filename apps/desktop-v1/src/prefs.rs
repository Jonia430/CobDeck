//! Persisted 1.0 preferences and the state directory.
//!
//! The 1.0 shell keeps its own state directory so a development build never
//! touches the 0.x installation's `state.json`, `layouts.json` or settings.
//! `COBDECK_V1_STATE_DIR` overrides it for tests and portable runs.

use std::path::PathBuf;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Global, SharedString, px};
use serde::{Deserialize, Serialize};

/// Environment override for the 1.0 state directory.
pub const STATE_DIR_ENV: &str = "COBDECK_V1_STATE_DIR";

pub fn state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(STATE_DIR_ENV) {
        return PathBuf::from(dir);
    }
    dirs::config_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cobdeck-v1")
}

pub fn ensure_state_dir() -> PathBuf {
    let dir = state_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn prefs_path() -> PathBuf {
    ensure_state_dir().join("prefs.json")
}

pub fn workspaces_path() -> PathBuf {
    ensure_state_dir().join("workspaces.json")
}

pub fn layouts_path() -> PathBuf {
    ensure_state_dir().join("layouts.json")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedPrefs {
    #[serde(default = "default_theme")]
    theme: String,
    #[serde(default = "default_terminal_font_size")]
    terminal_font_size: f32,
    #[serde(default = "default_ui_font_size")]
    ui_font_size: f32,
}

fn default_theme() -> String {
    "深色".to_string()
}

fn default_terminal_font_size() -> f32 {
    14.0
}

fn default_ui_font_size() -> f32 {
    14.0
}

impl Default for PersistedPrefs {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            terminal_font_size: default_terminal_font_size(),
            ui_font_size: default_ui_font_size(),
        }
    }
}

/// The 1.0 global preferences. Every setting is applied through [`update`], so
/// the theme, the panes and the persisted file change together.
#[derive(Clone, Debug)]
pub struct Prefs {
    pub theme: SharedString,
    pub terminal_font_size: f32,
    pub ui_font_size: f32,
}

impl Global for Prefs {}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: default_theme().into(),
            terminal_font_size: default_terminal_font_size(),
            ui_font_size: default_ui_font_size(),
        }
    }
}

impl Prefs {
    pub fn mode(&self) -> ThemeMode {
        if matches!(self.theme.as_ref(), "浅色" | "light") {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        }
    }
}

fn load() -> Prefs {
    let path = prefs_path();
    let Ok(bytes) = std::fs::read(&path) else {
        return Prefs::default();
    };
    let Ok(persisted) = serde_json::from_slice::<PersistedPrefs>(&bytes) else {
        log::warn!("1.0 prefs: ignoring unreadable {}", path.display());
        return Prefs::default();
    };
    Prefs {
        theme: persisted.theme.into(),
        terminal_font_size: persisted.terminal_font_size.clamp(8.0, 32.0),
        ui_font_size: persisted.ui_font_size.clamp(11.0, 22.0),
    }
}

fn save(prefs: &Prefs) {
    let persisted = PersistedPrefs {
        theme: prefs.theme.to_string(),
        terminal_font_size: prefs.terminal_font_size,
        ui_font_size: prefs.ui_font_size,
    };
    let Ok(bytes) = serde_json::to_vec_pretty(&persisted) else {
        return;
    };
    if let Err(error) = cob_persist::write_atomic(&prefs_path(), &bytes) {
        log::warn!("1.0 prefs: write failed: {error}");
    }
}

/// Load the prefs, install them as the global and apply the gpui-kit theme.
pub fn install(cx: &mut App) {
    let prefs = load();
    apply_theme(&prefs, cx);
    cx.set_global(prefs);
}

/// Change one preference, persist it and publish the new global so the shell's
/// `observe_global::<Prefs>` handler re-styles open panes.
pub fn update(cx: &mut App, change: impl FnOnce(&mut Prefs)) {
    let mut prefs = cx.global::<Prefs>().clone();
    change(&mut prefs);
    prefs.terminal_font_size = prefs.terminal_font_size.clamp(8.0, 32.0);
    prefs.ui_font_size = prefs.ui_font_size.clamp(11.0, 22.0);
    save(&prefs);
    apply_theme(&prefs, cx);
    cx.set_global(prefs);
}

/// Apply the theme and interface scale to the gpui-kit globals.
pub fn apply_theme(prefs: &Prefs, cx: &mut App) {
    Theme::change(prefs.mode(), None, cx);
    Theme::update(cx, |theme| {
        theme.font_size = px(prefs.ui_font_size);
    });
    cx.refresh_windows();
}
