//! Persisted 1.0 preferences and the state directory.
//!
//! The 1.0 shell keeps its own state directory so a development build never
//! touches the 0.x installation's `state.json`, `layouts.json` or settings.
//! `COBDECK_V1_STATE_DIR` overrides it for tests and portable runs.

use std::path::PathBuf;

use gpui_kit::{App, Global, SharedString};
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

/// Saved SSH profiles (password ciphertext only) for one-click reconnects and
/// the startup restore.
pub fn ssh_sessions_path() -> PathBuf {
    ensure_state_dir().join("ssh-sessions.json")
}

/// The window mode the last run left, read before any window exists.
pub fn last_session_path() -> PathBuf {
    ensure_state_dir().join("last-session.json")
}

/// Known-hosts fallback used when `~/.ssh/known_hosts` is not writable, the
/// same policy as 0.x: the app-owned file keeps a trusted key across runs.
pub fn known_hosts_fallback() -> PathBuf {
    ensure_state_dir().join("known_hosts")
}

/// Per-host state directory. A remote window owns its workspace list and
/// layouts here, separate from every other host and from the local window.
pub fn remote_state_dir(user: &str, host: &str, port: u16) -> PathBuf {
    let dir = ensure_state_dir()
        .join("remote")
        .join(format!("{user}@{host}-{port}"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn remote_workspaces_path(user: &str, host: &str, port: u16) -> PathBuf {
    remote_state_dir(user, host, port).join("workspaces.json")
}

pub fn remote_layouts_path(user: &str, host: &str, port: u16) -> PathBuf {
    remote_state_dir(user, host, port).join("layouts.json")
}

/// The workbench size a fresh install opens at. A saved size from a previous
/// run replaces it, like the 0.x shell.
pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1440.0, 900.0);

/// Below this the layout is unusable; also the platform's minimum size.
pub const MIN_WINDOW_SIZE: (f32, f32) = (980.0, 620.0);

/// Margin kept free around a restored window on the current display.
const WINDOW_MARGIN: f32 = 24.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedPrefs {
    #[serde(default = "default_theme_id")]
    theme: String,
    #[serde(default = "default_terminal_font_size")]
    terminal_font_size: f32,
    /// Empty means the gpui-kit theme's mono family.
    #[serde(default)]
    terminal_font_family: String,
    #[serde(default = "default_ui_font_size")]
    ui_font_size: f32,
    /// Editor / code font size (gpui-kit's `mono_font_size`).
    #[serde(default = "default_code_font_size")]
    code_font_size: f32,
    /// Whether finishing a text selection copies it to the clipboard.
    #[serde(default)]
    copy_on_select: bool,
    /// Whether a working agent's status dot pulses.
    #[serde(default = "default_true")]
    status_motion: bool,
    /// Whether a turn that finishes in a background tab raises a notification.
    #[serde(default = "default_true")]
    agent_notifications: bool,
    /// Whether a successful SSH login is remembered so the next launch can
    /// restore the remote window without asking for the password again.
    #[serde(default = "default_true")]
    remember_ssh_sessions: bool,
    /// Whether a connection made from a remote window joins that window.
    #[serde(default)]
    multi_host_window: bool,
    /// UI locale: `zh-CN` or `en`.
    #[serde(default = "default_language")]
    language: String,
    /// The windowed size the last run left; `None` before the first save.
    #[serde(default)]
    window_width: Option<f32>,
    #[serde(default)]
    window_height: Option<f32>,
}

fn default_language() -> String {
    crate::i18n::ZH_CN.to_string()
}

fn default_theme_id() -> String {
    crate::theme::DEFAULT_THEME_ID.to_string()
}

fn default_terminal_font_size() -> f32 {
    14.0
}

fn default_ui_font_size() -> f32 {
    14.0
}

fn default_code_font_size() -> f32 {
    14.0
}

fn default_true() -> bool {
    true
}

impl Default for PersistedPrefs {
    fn default() -> Self {
        Self {
            theme: default_theme_id(),
            terminal_font_size: default_terminal_font_size(),
            terminal_font_family: String::new(),
            ui_font_size: default_ui_font_size(),
            code_font_size: default_code_font_size(),
            copy_on_select: false,
            status_motion: true,
            agent_notifications: true,
            remember_ssh_sessions: true,
            multi_host_window: false,
            language: default_language(),
            window_width: None,
            window_height: None,
        }
    }
}

/// The 1.0 global preferences. Every setting is applied through [`update`], so
/// the theme, the panes and the persisted file change together.
#[derive(Clone, Debug)]
pub struct Prefs {
    pub theme: SharedString,
    pub terminal_font_size: f32,
    /// Empty means the gpui-kit theme's mono family.
    pub terminal_font_family: String,
    pub ui_font_size: f32,
    /// Editor / code font size (gpui-kit's `mono_font_size`).
    pub code_font_size: f32,
    /// Whether finishing a text selection copies it to the clipboard.
    pub copy_on_select: bool,
    /// Whether a working agent's status dot pulses.
    pub status_motion: bool,
    /// Whether a turn that finishes in a background tab raises a notification.
    pub agent_notifications: bool,
    /// Whether a successful SSH login is remembered for the next launch.
    pub remember_ssh_sessions: bool,
    /// Whether a connection made from a remote window joins that window.
    pub multi_host_window: bool,
    /// UI locale: `zh-CN` or `en`.
    pub language: String,
    /// The windowed size the last run left; `None` before the first save.
    pub window_width: Option<f32>,
    pub window_height: Option<f32>,
}

impl Global for Prefs {}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: crate::theme::DEFAULT_THEME_ID.into(),
            terminal_font_size: default_terminal_font_size(),
            terminal_font_family: String::new(),
            ui_font_size: default_ui_font_size(),
            code_font_size: default_code_font_size(),
            copy_on_select: false,
            status_motion: true,
            agent_notifications: true,
            remember_ssh_sessions: true,
            multi_host_window: false,
            language: default_language(),
            window_width: None,
            window_height: None,
        }
    }
}

/// Runtime-only terminal font offset, shared by the window like ELYTerminal's
/// zoom. It is deliberately not persisted: Ctrl+/- adjust the session, the
/// settings page owns the saved size.
#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalZoom(pub f32);

impl Global for TerminalZoom {}

/// The terminal font size after the runtime zoom, clamped to the same range as
/// the setting.
pub fn terminal_size(cx: &App) -> f32 {
    (cx.global::<Prefs>().terminal_font_size + cx.global::<TerminalZoom>().0).clamp(8.0, 32.0)
}

pub fn zoom_terminal(cx: &mut App, step: f32) {
    let zoom = cx.global::<TerminalZoom>().0 + step;
    cx.set_global(TerminalZoom(zoom.clamp(-16.0, 24.0)));
}

pub fn reset_terminal_zoom(cx: &mut App) {
    cx.set_global(TerminalZoom::default());
}

/// The terminal's font family: the user's choice, otherwise the gpui-kit
/// theme's mono family.
pub fn terminal_font_family(prefs: &Prefs, default: SharedString) -> SharedString {
    if prefs.terminal_font_family.trim().is_empty() {
        default
    } else {
        SharedString::from(prefs.terminal_font_family.clone())
    }
}

impl Prefs {
    /// The active theme package.
    pub fn theme_package(&self) -> &'static crate::theme::ThemePackage {
        crate::theme::resolve(&self.theme)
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
        theme: crate::theme::normalize_id(&persisted.theme).into(),
        terminal_font_size: persisted.terminal_font_size.clamp(8.0, 32.0),
        terminal_font_family: persisted.terminal_font_family,
        ui_font_size: persisted.ui_font_size.clamp(11.0, 22.0),
        code_font_size: persisted.code_font_size.clamp(8.0, 32.0),
        copy_on_select: persisted.copy_on_select,
        status_motion: persisted.status_motion,
        agent_notifications: persisted.agent_notifications,
        remember_ssh_sessions: persisted.remember_ssh_sessions,
        multi_host_window: persisted.multi_host_window,
        language: crate::i18n::normalize(&persisted.language).to_string(),
        window_width: persisted
            .window_width
            .filter(|size| size.is_finite() && *size > 0.0),
        window_height: persisted
            .window_height
            .filter(|size| size.is_finite() && *size > 0.0),
    }
}

fn save(prefs: &Prefs) {
    let persisted = PersistedPrefs {
        theme: prefs.theme.to_string(),
        terminal_font_size: prefs.terminal_font_size,
        terminal_font_family: prefs.terminal_font_family.clone(),
        ui_font_size: prefs.ui_font_size,
        code_font_size: prefs.code_font_size,
        copy_on_select: prefs.copy_on_select,
        status_motion: prefs.status_motion,
        agent_notifications: prefs.agent_notifications,
        remember_ssh_sessions: prefs.remember_ssh_sessions,
        multi_host_window: prefs.multi_host_window,
        language: prefs.language.clone(),
        window_width: prefs.window_width,
        window_height: prefs.window_height,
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
    crate::i18n::set_language(&prefs.language);
    apply_theme(&prefs, cx);
    cx.set_global(prefs);
    cx.set_global(TerminalZoom::default());
}

/// Change one preference, persist it and publish the new global so the shell's
/// `observe_global::<Prefs>` handler re-styles open panes.
pub fn update(cx: &mut App, change: impl FnOnce(&mut Prefs)) {
    let mut prefs = cx.global::<Prefs>().clone();
    change(&mut prefs);
    prefs.terminal_font_size = prefs.terminal_font_size.clamp(8.0, 32.0);
    prefs.ui_font_size = prefs.ui_font_size.clamp(11.0, 22.0);
    prefs.code_font_size = prefs.code_font_size.clamp(8.0, 32.0);
    prefs.language = crate::i18n::normalize(&prefs.language).to_string();
    save(&prefs);
    crate::i18n::set_language(&prefs.language);
    apply_theme(&prefs, cx);
    cx.set_global(prefs);
}

/// The size the window opens at: the size the last run left, clamped so a
/// window saved on a bigger display still fits this one.
pub fn initial_window_size(prefs: &Prefs, display_width: f32, display_height: f32) -> (f32, f32) {
    let max_width = (display_width - WINDOW_MARGIN).max(1.0);
    let max_height = (display_height - WINDOW_MARGIN).max(1.0);
    let min_width = MIN_WINDOW_SIZE.0.min(max_width);
    let min_height = MIN_WINDOW_SIZE.1.min(max_height);
    let width = prefs.window_width.unwrap_or(DEFAULT_WINDOW_SIZE.0);
    let height = prefs.window_height.unwrap_or(DEFAULT_WINDOW_SIZE.1);
    (
        width.clamp(min_width, max_width),
        height.clamp(min_height, max_height),
    )
}

/// Record the windowed size for the next launch. The theme and the fonts are
/// untouched, so no window needs restyling; only a real change is written.
pub fn save_window_size(cx: &mut App, width: f32, height: f32) {
    let mut prefs = cx.global::<Prefs>().clone();
    let unchanged = prefs
        .window_width
        .is_some_and(|saved| (saved - width).abs() <= 2.0)
        && prefs
            .window_height
            .is_some_and(|saved| (saved - height).abs() <= 2.0);
    if unchanged {
        return;
    }
    prefs.window_width = Some(width);
    prefs.window_height = Some(height);
    save(&prefs);
    cx.set_global(prefs);
}

/// Apply the selected theme package and the interface scale to the gpui-kit
/// globals. This is the only writer of the chrome theme.
pub fn apply_theme(prefs: &Prefs, cx: &mut App) {
    prefs
        .theme_package()
        .apply(prefs.ui_font_size, prefs.code_font_size, cx);
}

/// Switch to the next theme in the catalog and persist it. The single entry
/// point for the title-bar button and the command palette.
pub fn cycle_theme(cx: &mut App) {
    let next = crate::theme::next_theme(&cx.global::<Prefs>().theme);
    let id = next.id.clone();
    update(cx, |prefs| prefs.theme = id.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_install_opens_at_the_workbench_size() {
        let prefs = Prefs::default();
        assert_eq!(
            initial_window_size(&prefs, 2560.0, 1440.0),
            DEFAULT_WINDOW_SIZE
        );
    }

    #[test]
    fn a_fresh_install_uses_the_default_theme_package() {
        let prefs = Prefs::default();
        assert_eq!(prefs.theme.as_ref(), crate::theme::DEFAULT_THEME_ID);
        assert!(prefs.theme_package().is_dark());
    }

    /// Splitting a window that always reopens at the default size is what
    /// makes every pane far narrower than the one the user works in, so the
    /// saved size must survive the next launch.
    #[test]
    fn the_saved_size_is_kept_when_it_fits() {
        let prefs = Prefs {
            window_width: Some(2100.0),
            window_height: Some(1180.0),
            ..Default::default()
        };
        assert_eq!(
            initial_window_size(&prefs, 2560.0, 1440.0),
            (2100.0, 1180.0)
        );
    }

    #[test]
    fn a_saved_size_from_a_bigger_display_is_clamped() {
        let prefs = Prefs {
            window_width: Some(3000.0),
            window_height: Some(1800.0),
            ..Default::default()
        };
        let (width, height) = initial_window_size(&prefs, 1600.0, 1000.0);
        assert!(width <= 1600.0 && height <= 1000.0);
        assert!(width >= MIN_WINDOW_SIZE.0 && height >= MIN_WINDOW_SIZE.1);
    }
}
