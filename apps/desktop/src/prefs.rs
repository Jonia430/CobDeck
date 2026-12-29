//! Persisted 1.0 preferences and the state directory.
//!
//! CobDeck keeps all data in `.cobdeck` beside the executable. The one-way
//! compatibility import in
//! [`crate::legacy_migration`] runs before these files are loaded.
//! `COBDECK_STATE_DIR` overrides the location for tests and portable runs.
//! `COBDECK_V1_STATE_DIR` remains a compatibility alias.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub use cob_config::{
    AutoSaveMode, TerminalMiddleClickAction, TerminalRightClickAction, TerminalSelectionAction,
};
use gpui_kit::{App, Global, SharedString};
use serde::{Deserialize, Serialize};

use crate::updates::UpdateSource;

/// Environment override for the application state directory.
pub const STATE_DIR_ENV: &str = cob_brand::STATE_DIR_ENV;
const LEGACY_STATE_DIR_ENV: &str = "COBDECK_V1_STATE_DIR";

pub fn state_dir() -> PathBuf {
    static RESOLVED: OnceLock<PathBuf> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            resolve_state_dir(
                std::env::var_os(STATE_DIR_ENV).or_else(|| std::env::var_os(LEGACY_STATE_DIR_ENV)),
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(Path::to_path_buf)),
                dirs::config_dir(),
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            )
        })
        .clone()
}

fn resolve_state_dir(
    override_dir: Option<std::ffi::OsString>,
    exe_dir: Option<PathBuf>,
    config_dir: Option<PathBuf>,
    cwd: PathBuf,
) -> PathBuf {
    if let Some(dir) = override_dir.filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = exe_dir
        .as_deref()
        .map(|dir| dir.join(cob_brand::HIDDEN_DIR))
        .filter(|dir| writable_dir(dir))
    {
        return dir;
    }
    if let Some(dir) = config_dir
        .map(|dir| dir.join(cob_brand::SLUG))
        .filter(|dir| writable_dir(dir))
    {
        return dir;
    }
    cwd.join(cob_brand::HIDDEN_DIR)
}

fn writable_dir(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-probe");
    match std::fs::write(&probe, b"probe") {
        Ok(()) => {
            let _ = std::fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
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

/// Downloaded update packages live under the app-owned state directory rather
/// than the install directory, which may be read-only for per-user installs.
pub fn updates_dir() -> PathBuf {
    ensure_state_dir().join("updates")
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

pub fn local_history_path() -> PathBuf {
    let dir = ensure_state_dir().join("history");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("local.json")
}

pub fn remote_history_path(user: &str, host: &str, port: u16) -> PathBuf {
    let dir = remote_state_dir(user, host, port).join("history");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("commands.json")
}

pub const TERMINAL_SHORTCUT_ACTIONS: &[&str] = &[
    "terminal_copy",
    "terminal_paste",
    "terminal_beginning_of_line",
    "terminal_end_of_line",
    "terminal_delete_to_start",
    "terminal_delete_to_end",
    "terminal_delete_word",
    "terminal_reverse_search",
    "terminal_clear_screen",
    "terminal_yank",
];

/// Pane and terminal-window actions. They are dispatched by the shell, but
/// share the terminal focus scope for settings and conflict detection.
pub const PANE_SHORTCUT_ACTIONS: &[&str] = &[
    "split_right",
    "split_down",
    "close_pane",
    "toggle_pane_zoom",
    "toggle_line_timestamps",
    "open_pane_workspace",
    "focus_prev_pane",
    "focus_next_pane",
    "zoom_in",
    "zoom_out",
    "zoom_reset",
];

/// Application-level chords dispatched by the 1.0 shell. Keep this list in
/// sync with the settings page and `DeckApp::app_shortcut_command`.
pub const APP_SHORTCUT_ACTIONS: &[&str] = &[
    "palette",
    "settings",
    "new_tab",
    "quick_commands",
    "close_tab",
    "next_tab",
    "prev_tab",
    "toggle_dock",
    "find_files",
    "search_workspace",
    "toggle_sidebar",
    "refresh",
    "save",
    "markdown_preview",
];

pub fn default_app_shortcuts() -> BTreeMap<String, String> {
    [
        ("palette", "Ctrl+Shift+P"),
        ("settings", "Ctrl+,"),
        ("new_tab", "Ctrl+Shift+T"),
        ("quick_commands", "Ctrl+Shift+H"),
        ("close_tab", "Ctrl+Shift+W"),
        ("next_tab", "Ctrl+→"),
        ("prev_tab", "Ctrl+←"),
        ("toggle_dock", "Ctrl+Shift+E"),
        ("find_files", "Ctrl+Alt+P"),
        ("search_workspace", "Ctrl+Shift+F"),
        ("toggle_sidebar", "Ctrl+Shift+B"),
        ("refresh", "Ctrl+Shift+R"),
        ("save", "Ctrl+S"),
        ("markdown_preview", "Ctrl+Shift+V"),
    ]
    .into_iter()
    .map(|(action, chord)| (action.to_string(), chord.to_string()))
    .collect()
}

pub fn default_pane_shortcuts() -> BTreeMap<String, String> {
    [
        ("split_right", "Ctrl+Shift+→"),
        ("split_down", "Ctrl+Shift+↓"),
        ("close_pane", "Ctrl+Shift+X"),
        ("toggle_pane_zoom", "Ctrl+M"),
        ("toggle_line_timestamps", "Ctrl+Alt+T"),
        ("open_pane_workspace", "Ctrl+Shift+O"),
        ("focus_prev_pane", "Ctrl+Alt+←"),
        ("focus_next_pane", "Ctrl+Alt+→"),
        ("zoom_in", "Ctrl+="),
        ("zoom_out", "Ctrl+-"),
        ("zoom_reset", "Ctrl+0"),
    ]
    .into_iter()
    .map(|(action, chord)| (action.to_string(), chord.to_string()))
    .collect()
}

pub fn default_terminal_shortcuts() -> BTreeMap<String, String> {
    [
        ("terminal_copy", "Ctrl+Shift+C"),
        ("terminal_paste", "Ctrl+V"),
        ("terminal_beginning_of_line", "Ctrl+A"),
        ("terminal_end_of_line", "Ctrl+E"),
        ("terminal_delete_to_start", "Ctrl+U"),
        ("terminal_delete_to_end", "Ctrl+K"),
        ("terminal_delete_word", "Ctrl+W"),
        ("terminal_reverse_search", "Ctrl+R"),
        ("terminal_clear_screen", "Ctrl+L"),
        ("terminal_yank", "Ctrl+Y"),
    ]
    .into_iter()
    .map(|(action, chord)| (action.to_string(), chord.to_string()))
    .collect()
}

pub fn default_shortcuts() -> BTreeMap<String, String> {
    let mut shortcuts = default_app_shortcuts();
    shortcuts.extend(default_pane_shortcuts());
    shortcuts.extend(default_terminal_shortcuts());
    shortcuts
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutGroup {
    Global,
    Terminal,
}

/// The workbench size a fresh install opens at. A saved size from a previous
/// run replaces it, like the 0.x shell.
pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1440.0, 900.0);

/// Below this the layout is unusable; also the platform's minimum size.
pub const MIN_WINDOW_SIZE: (f32, f32) = (980.0, 620.0);

/// Margin kept free around a restored window on the current display.
const WINDOW_MARGIN: f32 = 24.0;

const PREFERENCES_DEFAULTS_VERSION: u32 = 4;

/// The persisted layout shared by every Git diff tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffViewMode {
    Unified,
    #[default]
    Split,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalTitleButton {
    Zoom,
    LineTimestamps,
    SplitRight,
    SplitDown,
    OpenWorkspace,
    Close,
}

pub const ALL_TERMINAL_TITLE_BUTTONS: [TerminalTitleButton; 6] = [
    TerminalTitleButton::Zoom,
    TerminalTitleButton::LineTimestamps,
    TerminalTitleButton::SplitRight,
    TerminalTitleButton::SplitDown,
    TerminalTitleButton::OpenWorkspace,
    TerminalTitleButton::Close,
];

fn default_terminal_title_buttons() -> Vec<TerminalTitleButton> {
    ALL_TERMINAL_TITLE_BUTTONS.to_vec()
}

pub(crate) fn normalize_terminal_title_buttons(
    buttons: impl IntoIterator<Item = TerminalTitleButton>,
) -> Vec<TerminalTitleButton> {
    let mut seen = std::collections::HashSet::new();
    let mut normalized = buttons
        .into_iter()
        .filter(|button| seen.insert(*button))
        .collect::<Vec<_>>();
    if let Some(index) = normalized
        .iter()
        .position(|button| *button == TerminalTitleButton::Zoom)
    {
        let zoom = normalized.remove(index);
        normalized.insert(0, zoom);
    }
    normalized
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedPrefs {
    /// One-time migration marker for changed product defaults. Zero means the
    /// file predates this marker.
    #[serde(default)]
    defaults_version: u32,
    #[serde(default = "default_theme_id")]
    theme: String,
    /// One radius for every themed control. Legacy files without this field
    /// use the unified default instead of keeping each theme's old scale.
    #[serde(default = "default_corner_radius")]
    corner_radius: f32,
    #[serde(default = "default_terminal_font_size")]
    terminal_font_size: f32,
    /// Empty means the bundled Nerd Font.
    #[serde(default)]
    terminal_font_family: String,
    /// Empty means the platform interface font.
    #[serde(default)]
    ui_font_family: String,
    #[serde(default = "default_ui_font_size")]
    ui_font_size: f32,
    /// Editor / code font size (gpui-kit's `mono_font_size`).
    #[serde(default = "default_code_font_size")]
    code_font_size: f32,
    /// Layout shared by every Git diff tab and remembered across launches.
    #[serde(default)]
    diff_mode: DiffViewMode,
    /// When dirty editor buffers are written automatically.
    #[serde(default)]
    auto_save: AutoSaveMode,
    /// Whether opening files and diffs each reuse their own preview tab until
    /// pinned with Save.
    #[serde(default = "default_true")]
    preview_tabs: bool,
    #[serde(default = "default_true")]
    cursor_navigation: bool,
    /// Legacy 1.0 boolean. Kept only so an existing prefs file can migrate to
    /// the three-state 0.1 selection policy without changing behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copy_on_select: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal_selection: Option<TerminalSelectionAction>,
    #[serde(default)]
    terminal_right_click: TerminalRightClickAction,
    #[serde(default)]
    terminal_middle_click: TerminalMiddleClickAction,
    /// Initial wall-clock gutter setting for newly opened terminals.
    #[serde(default, alias = "terminal_line_timestamps")]
    default_terminal_line_timestamps: bool,
    #[serde(default = "default_terminal_title_buttons")]
    terminal_title_buttons: Vec<TerminalTitleButton>,
    #[serde(default)]
    shortcuts: BTreeMap<String, String>,
    /// Whether a working agent's status dot pulses.
    #[serde(default)]
    status_motion: StatusMotionMode,
    /// Whether a turn that finishes in a background tab raises a notification.
    #[serde(default = "default_true")]
    agent_notifications: bool,
    /// Empty means the first installed agent with a chat protocol on this host.
    #[serde(default)]
    default_chat_agent: String,
    /// Whether a successful SSH login is remembered so the next launch can
    /// restore the remote window without asking for the password again.
    #[serde(default = "default_true")]
    remember_ssh_sessions: bool,
    /// Whether a connection made from a remote window joins that window.
    #[serde(default = "default_true")]
    multi_host_window: bool,
    /// Whether the FILES tree lists dotfiles and dot-directories.
    #[serde(default = "default_true")]
    show_hidden_files: bool,
    /// UI locale: `zh-CN` or `en`.
    #[serde(default = "default_language")]
    language: String,
    /// Fraction of the left column occupied by the workspace section.
    #[serde(default = "default_sidebar_workspaces_ratio")]
    sidebar_workspaces_ratio: f32,
    /// Release host used by the startup and manual update checks.
    #[serde(default)]
    update_source: UpdateSource,
    /// Whether the app checks the selected release host during startup.
    #[serde(default = "default_true")]
    auto_check_updates: bool,
    /// The windowed size the last run left; `None` before the first save.
    #[serde(default)]
    window_width: Option<f32>,
    #[serde(default)]
    window_height: Option<f32>,
    /// Reclaim remote sessions of workspaces not opened for this many days.
    #[serde(default = "default_workspace_session_idle_days")]
    workspace_session_idle_days: u32,
}

/// Allowed retention periods (days) shown in settings.
pub const WORKSPACE_SESSION_IDLE_DAY_OPTIONS: &[u32] = &[1, 3, 7, 14, 30];
pub const DEFAULT_WORKSPACE_SESSION_IDLE_DAYS: u32 = 7;

fn default_workspace_session_idle_days() -> u32 {
    DEFAULT_WORKSPACE_SESSION_IDLE_DAYS
}

fn normalize_workspace_session_idle_days(days: u32) -> u32 {
    if WORKSPACE_SESSION_IDLE_DAY_OPTIONS.contains(&days) {
        days
    } else {
        DEFAULT_WORKSPACE_SESSION_IDLE_DAYS
    }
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

pub const DEFAULT_CORNER_RADIUS: f32 = 6.0;
pub const MIN_CORNER_RADIUS: f32 = 0.0;
pub const MAX_CORNER_RADIUS: f32 = 24.0;
pub const AUTO_SAVE_DELAY_MS: u64 = 350;

fn default_corner_radius() -> f32 {
    DEFAULT_CORNER_RADIUS
}

fn normalize_corner_radius(radius: f32) -> f32 {
    if radius.is_finite() {
        radius.clamp(MIN_CORNER_RADIUS, MAX_CORNER_RADIUS)
    } else {
        DEFAULT_CORNER_RADIUS
    }
}

fn default_ui_font_size() -> f32 {
    14.0
}

fn default_code_font_size() -> f32 {
    14.0
}

pub const MIN_SIDEBAR_WORKSPACES_RATIO: f32 = 0.1;
pub const MAX_SIDEBAR_WORKSPACES_RATIO: f32 = 0.9;
pub const DEFAULT_SIDEBAR_WORKSPACES_RATIO: f32 = 0.5;

fn default_sidebar_workspaces_ratio() -> f32 {
    DEFAULT_SIDEBAR_WORKSPACES_RATIO
}

fn default_true() -> bool {
    true
}

/// Whether a working agent's status dot pulses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusMotionMode {
    /// Pulse unless the system "show animations" setting is off.
    #[default]
    System,
    /// Pulse regardless of the system setting.
    Always,
    /// Keep the dot steady.
    Off,
}

impl<'de> Deserialize<'de> for StatusMotionMode {
    /// Accepts the mode names and the 1.0 boolean, where `true` meant
    /// "follow the system" and `false` meant off.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Flag(bool),
            Name(String),
        }
        Ok(match Raw::deserialize(deserializer)? {
            Raw::Flag(true) => Self::System,
            Raw::Flag(false) => Self::Off,
            Raw::Name(name) => match name.as_str() {
                "always" => Self::Always,
                "off" => Self::Off,
                _ => Self::System,
            },
        })
    }
}

impl Default for PersistedPrefs {
    fn default() -> Self {
        Self {
            defaults_version: PREFERENCES_DEFAULTS_VERSION,
            theme: default_theme_id(),
            corner_radius: default_corner_radius(),
            terminal_font_size: default_terminal_font_size(),
            terminal_font_family: String::new(),
            ui_font_family: String::new(),
            ui_font_size: default_ui_font_size(),
            code_font_size: default_code_font_size(),
            diff_mode: DiffViewMode::Split,
            auto_save: AutoSaveMode::AfterDelay,
            preview_tabs: true,
            cursor_navigation: true,
            copy_on_select: None,
            terminal_selection: None,
            terminal_right_click: TerminalRightClickAction::CopyOrPaste,
            terminal_middle_click: TerminalMiddleClickAction::None,
            default_terminal_line_timestamps: false,
            terminal_title_buttons: default_terminal_title_buttons(),
            shortcuts: default_shortcuts(),
            status_motion: StatusMotionMode::System,
            agent_notifications: true,
            default_chat_agent: String::new(),
            remember_ssh_sessions: true,
            multi_host_window: true,
            show_hidden_files: true,
            language: default_language(),
            sidebar_workspaces_ratio: default_sidebar_workspaces_ratio(),
            update_source: UpdateSource::default(),
            auto_check_updates: true,
            window_width: None,
            window_height: None,
            workspace_session_idle_days: default_workspace_session_idle_days(),
        }
    }
}

/// The 1.0 global preferences. Every setting is applied through [`update`], so
/// the theme, the panes and the persisted file change together.
#[derive(Clone, Debug)]
pub struct Prefs {
    pub theme: SharedString,
    /// Applied to every themed radius token, so changing themes cannot make
    /// one button or card use a second corner scale.
    pub corner_radius: f32,
    pub terminal_font_size: f32,
    /// Empty means the bundled Nerd Font.
    pub terminal_font_family: String,
    /// Empty means the platform interface font.
    pub ui_font_family: String,
    pub ui_font_size: f32,
    /// Editor / code font size (gpui-kit's `mono_font_size`).
    pub code_font_size: f32,
    /// Layout shared by every Git diff tab and remembered across launches.
    pub diff_mode: DiffViewMode,
    /// When dirty editor buffers are written automatically.
    pub auto_save: AutoSaveMode,
    /// Whether opening files and diffs each reuse their own preview tab until
    /// pinned with Save.
    pub preview_tabs: bool,
    pub cursor_navigation: bool,
    pub terminal_selection: TerminalSelectionAction,
    pub terminal_right_click: TerminalRightClickAction,
    pub terminal_middle_click: TerminalMiddleClickAction,
    /// Initial line-timestamp setting for newly opened terminals. Existing
    /// terminals keep their own setting.
    pub default_terminal_line_timestamps: bool,
    /// Buttons kept visible in the terminal title bar, in display order.
    pub terminal_title_buttons: Vec<TerminalTitleButton>,
    /// Configurable terminal chords keyed by the 0.1 action names.
    pub shortcuts: BTreeMap<String, String>,
    /// Whether a working agent's status dot pulses.
    pub status_motion: StatusMotionMode,
    /// Whether a turn that finishes in a background tab raises a notification.
    pub agent_notifications: bool,
    pub default_chat_agent: String,
    /// Whether a successful SSH login is remembered for the next launch.
    pub remember_ssh_sessions: bool,
    /// Whether a connection made from a remote window joins that window.
    pub multi_host_window: bool,
    /// Whether the FILES tree lists dotfiles and dot-directories.
    pub show_hidden_files: bool,
    /// UI locale: `zh-CN` or `en`.
    pub language: String,
    /// Fraction of the left column occupied by the workspace section.
    pub sidebar_workspaces_ratio: f32,
    /// Release host used for version checks.
    pub update_source: UpdateSource,
    /// Whether the app checks for updates during startup.
    pub auto_check_updates: bool,
    /// The windowed size the last run left; `None` before the first save.
    pub window_width: Option<f32>,
    pub window_height: Option<f32>,
    /// Workspaces not opened for this many days have their remote sessions
    /// reclaimed when next opened (layout only is restored).
    pub workspace_session_idle_days: u32,
}

impl Global for Prefs {}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: crate::theme::DEFAULT_THEME_ID.into(),
            corner_radius: default_corner_radius(),
            terminal_font_size: default_terminal_font_size(),
            terminal_font_family: String::new(),
            ui_font_family: String::new(),
            ui_font_size: default_ui_font_size(),
            code_font_size: default_code_font_size(),
            diff_mode: DiffViewMode::Split,
            auto_save: AutoSaveMode::AfterDelay,
            preview_tabs: true,
            cursor_navigation: true,
            terminal_selection: TerminalSelectionAction::CopyAndKeep,
            terminal_right_click: TerminalRightClickAction::CopyOrPaste,
            terminal_middle_click: TerminalMiddleClickAction::None,
            default_terminal_line_timestamps: false,
            terminal_title_buttons: default_terminal_title_buttons(),
            shortcuts: default_shortcuts(),
            status_motion: StatusMotionMode::System,
            agent_notifications: true,
            default_chat_agent: String::new(),
            remember_ssh_sessions: true,
            multi_host_window: true,
            show_hidden_files: true,
            language: default_language(),
            sidebar_workspaces_ratio: default_sidebar_workspaces_ratio(),
            update_source: UpdateSource::default(),
            auto_check_updates: true,
            window_width: None,
            window_height: None,
            workspace_session_idle_days: default_workspace_session_idle_days(),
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

/// The terminal's font family: the user's choice, otherwise the bundled
/// Nerd Font supplied by the active theme.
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

fn shortcut_category(action: &str) -> Option<bool> {
    if APP_SHORTCUT_ACTIONS.contains(&action) {
        Some(true)
    } else if PANE_SHORTCUT_ACTIONS.contains(&action) || TERMINAL_SHORTCUT_ACTIONS.contains(&action)
    {
        Some(false)
    } else {
        None
    }
}

fn shortcut_conflicts_other(
    shortcuts: &BTreeMap<String, String>,
    action: &str,
    chord: &str,
) -> bool {
    let Some(category) = shortcut_category(action) else {
        return false;
    };
    shortcuts.iter().any(|(other, used)| {
        other != action
            && shortcut_category(other) == Some(category)
            && !chord.is_empty()
            && used.eq_ignore_ascii_case(chord)
    })
}

pub fn shortcut_conflict(shortcuts: &BTreeMap<String, String>, action: &str) -> bool {
    shortcuts
        .get(action)
        .is_some_and(|chord| shortcut_conflicts_other(shortcuts, action, chord))
}

fn normalize_shortcuts(shortcuts: &mut BTreeMap<String, String>) {
    let defaults = default_shortcuts();
    if shortcuts.is_empty() {
        *shortcuts = defaults;
        return;
    }
    if let Some(legacy) = shortcuts.remove("focus_pane")
        && !legacy.eq_ignore_ascii_case("Ctrl+Alt+Tab")
    {
        shortcuts
            .entry("focus_next_pane".to_string())
            .or_insert(legacy);
    }
    for chord in shortcuts.values_mut() {
        *chord = normalize_shortcut_chord(chord);
    }

    for action in APP_SHORTCUT_ACTIONS
        .iter()
        .chain(PANE_SHORTCUT_ACTIONS.iter())
        .chain(TERMINAL_SHORTCUT_ACTIONS.iter())
    {
        if shortcuts.contains_key(*action) {
            continue;
        }
        let chord = defaults.get(*action).cloned().unwrap_or_default();
        // An action added by an upgrade must not steal a chord the user has
        // already assigned to another action in the same focus scope.
        let chord = if shortcut_conflicts_other(shortcuts, action, &chord) {
            String::new()
        } else {
            chord
        };
        shortcuts.insert((*action).to_string(), chord);
    }
    shortcuts.retain(|action, _| shortcut_category(action).is_some());
}

pub fn set_shortcut(cx: &mut App, action: impl Into<String>, chord: impl Into<String>) {
    let action = action.into();
    let chord = chord.into();
    update(cx, |prefs| {
        prefs.shortcuts.insert(action, chord);
    });
}

pub fn reset_shortcut_group(cx: &mut App, group: ShortcutGroup) {
    update(cx, |prefs| {
        reset_shortcut_group_in(&mut prefs.shortcuts, group);
    });
}

fn reset_shortcut_group_in(shortcuts: &mut BTreeMap<String, String>, group: ShortcutGroup) {
    let defaults = match group {
        ShortcutGroup::Global => {
            let mut defaults = default_app_shortcuts();
            defaults.extend(default_pane_shortcuts());
            defaults
        }
        ShortcutGroup::Terminal => default_terminal_shortcuts(),
    };
    for (action, chord) in defaults {
        shortcuts.insert(action, chord);
    }
}

pub fn matching_app_shortcut<'a>(
    shortcuts: &'a BTreeMap<String, String>,
    keystroke: &gpui_kit::Keystroke,
) -> Option<&'a str> {
    APP_SHORTCUT_ACTIONS
        .iter()
        .chain(PANE_SHORTCUT_ACTIONS.iter())
        .find_map(|action| {
            let chord = shortcuts.get(*action)?;
            (!chord.is_empty() && chord_matches(chord, keystroke)).then_some(*action)
        })
}

pub fn matching_terminal_shortcut<'a>(
    shortcuts: &'a BTreeMap<String, String>,
    keystroke: &gpui_kit::Keystroke,
) -> Option<&'a str> {
    shortcuts
        .iter()
        .filter(|(action, chord)| {
            !chord.is_empty() && TERMINAL_SHORTCUT_ACTIONS.contains(&action.as_str())
        })
        .find_map(|(action, chord)| chord_matches(chord, keystroke).then_some(action.as_str()))
}

pub fn format_shortcut(keystroke: &gpui_kit::Keystroke) -> String {
    let mut parts = Vec::new();
    if keystroke.modifiers.control || keystroke.modifiers.platform {
        parts.push("Ctrl".to_string());
    }
    if keystroke.modifiers.alt {
        parts.push("Alt".to_string());
    }
    if keystroke.modifiers.shift {
        parts.push("Shift".to_string());
    }
    let key = if keystroke.key.eq_ignore_ascii_case("space") {
        "SPACE".to_string()
    } else {
        match canonical_key_token(&keystroke.key) {
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            _ => keystroke.key.to_uppercase(),
        }
    };
    parts.push(key);
    parts.join("+")
}

fn canonical_key_token(key: &str) -> &str {
    if key.eq_ignore_ascii_case("left") || key.eq_ignore_ascii_case("arrowleft") || key == "←" {
        "left"
    } else if key.eq_ignore_ascii_case("right")
        || key.eq_ignore_ascii_case("arrowright")
        || key == "→"
    {
        "right"
    } else if key.eq_ignore_ascii_case("up") || key.eq_ignore_ascii_case("arrowup") || key == "↑"
    {
        "up"
    } else if key.eq_ignore_ascii_case("down")
        || key.eq_ignore_ascii_case("arrowdown")
        || key == "↓"
    {
        "down"
    } else {
        key
    }
}

fn normalize_shortcut_chord(chord: &str) -> String {
    let mut parts = chord.split('+').collect::<Vec<_>>();
    if let Some(key) = parts.last_mut() {
        *key = match canonical_key_token(key) {
            "left" => "←",
            "right" => "→",
            "up" => "↑",
            "down" => "↓",
            _ => key,
        };
    }
    parts.join("+")
}

fn chord_matches(chord: &str, keystroke: &gpui_kit::Keystroke) -> bool {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut key = "";
    for part in chord.split('+') {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmd" | "command" | "meta" => ctrl = true,
            "shift" => shift = true,
            "alt" | "option" => alt = true,
            _ => key = part,
        }
    }
    if ctrl != (keystroke.modifiers.control || keystroke.modifiers.platform)
        || shift != keystroke.modifiers.shift
        || alt != keystroke.modifiers.alt
    {
        return false;
    }
    let key = canonical_key_token(key);
    let typed = canonical_key_token(&keystroke.key);
    let character = keystroke.key_char.as_deref().map(canonical_key_token);
    key.eq_ignore_ascii_case(typed)
        || character.is_some_and(|character| key.eq_ignore_ascii_case(character))
}

fn migrate_persisted_defaults(persisted: &mut PersistedPrefs) {
    if persisted.defaults_version >= PREFERENCES_DEFAULTS_VERSION {
        return;
    }

    for (action, old_default, new_default) in [
        ("split_right", "Ctrl+Alt+Shift+→", "Ctrl+Shift+→"),
        ("split_down", "Ctrl+Alt+Shift+↓", "Ctrl+Shift+↓"),
        ("close_pane", "Ctrl+Alt+Shift+W", "Ctrl+Shift+X"),
        ("toggle_pane_zoom", "Ctrl+Shift+M", "Ctrl+M"),
    ] {
        if persisted
            .shortcuts
            .get(action)
            .is_some_and(|chord| normalize_shortcut_chord(chord).eq_ignore_ascii_case(old_default))
        {
            persisted
                .shortcuts
                .insert(action.to_string(), new_default.to_string());
        }
    }
    if persisted.shortcuts.get("settings").map(String::as_str) == Some("Ctrl+Shift+O") {
        persisted
            .shortcuts
            .insert("settings".to_string(), "Ctrl+,".to_string());
    }
    if persisted
        .shortcuts
        .get("terminal_paste")
        .map(String::as_str)
        == Some("Ctrl+Shift+V")
    {
        persisted
            .shortcuts
            .insert("terminal_paste".to_string(), "Ctrl+V".to_string());
    }
    if persisted.terminal_selection == Some(TerminalSelectionAction::CopyAndClear) {
        persisted.terminal_selection = Some(TerminalSelectionAction::CopyAndKeep);
    }
    if persisted.terminal_right_click == TerminalRightClickAction::Paste {
        persisted.terminal_right_click = TerminalRightClickAction::CopyOrPaste;
    }
    persisted.multi_host_window = true;
    persisted.defaults_version = PREFERENCES_DEFAULTS_VERSION;
}

fn load() -> Prefs {
    let path = prefs_path();
    let Ok(bytes) = std::fs::read(&path) else {
        return Prefs::default();
    };
    let Ok(mut persisted) = serde_json::from_slice::<PersistedPrefs>(&bytes) else {
        log::warn!("1.0 prefs: ignoring unreadable {}", path.display());
        return Prefs::default();
    };
    migrate_persisted_defaults(&mut persisted);
    let terminal_selection =
        migrate_terminal_selection(persisted.terminal_selection, persisted.copy_on_select);
    let mut shortcuts = persisted.shortcuts;
    normalize_shortcuts(&mut shortcuts);
    Prefs {
        theme: crate::theme::normalize_id(&persisted.theme).into(),
        corner_radius: normalize_corner_radius(persisted.corner_radius),
        terminal_font_size: persisted.terminal_font_size.clamp(8.0, 32.0),
        terminal_font_family: persisted.terminal_font_family,
        ui_font_family: persisted.ui_font_family,
        ui_font_size: persisted.ui_font_size.clamp(11.0, 22.0),
        code_font_size: persisted.code_font_size.clamp(8.0, 32.0),
        diff_mode: persisted.diff_mode,
        auto_save: persisted.auto_save,
        preview_tabs: persisted.preview_tabs,
        cursor_navigation: persisted.cursor_navigation,
        terminal_selection,
        terminal_right_click: persisted.terminal_right_click,
        terminal_middle_click: persisted.terminal_middle_click,
        default_terminal_line_timestamps: persisted.default_terminal_line_timestamps,
        terminal_title_buttons: normalize_terminal_title_buttons(persisted.terminal_title_buttons),
        shortcuts,
        status_motion: persisted.status_motion,
        agent_notifications: persisted.agent_notifications,
        default_chat_agent: persisted.default_chat_agent,
        remember_ssh_sessions: persisted.remember_ssh_sessions,
        multi_host_window: persisted.multi_host_window,
        show_hidden_files: persisted.show_hidden_files,
        language: crate::i18n::normalize(&persisted.language).to_string(),
        sidebar_workspaces_ratio: persisted
            .sidebar_workspaces_ratio
            .clamp(MIN_SIDEBAR_WORKSPACES_RATIO, MAX_SIDEBAR_WORKSPACES_RATIO),
        update_source: persisted.update_source,
        auto_check_updates: persisted.auto_check_updates,
        window_width: persisted
            .window_width
            .filter(|size| size.is_finite() && *size > 0.0),
        window_height: persisted
            .window_height
            .filter(|size| size.is_finite() && *size > 0.0),
        workspace_session_idle_days: normalize_workspace_session_idle_days(
            persisted.workspace_session_idle_days,
        ),
    }
}

fn migrate_terminal_selection(
    current: Option<TerminalSelectionAction>,
    legacy_copy_on_select: Option<bool>,
) -> TerminalSelectionAction {
    current.unwrap_or(match legacy_copy_on_select {
        Some(true) => TerminalSelectionAction::CopyAndKeep,
        Some(false) => TerminalSelectionAction::KeepOnly,
        None => TerminalSelectionAction::CopyAndKeep,
    })
}

fn save(prefs: &Prefs) {
    let persisted = PersistedPrefs {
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
        multi_host_window: prefs.multi_host_window,
        show_hidden_files: prefs.show_hidden_files,
        language: prefs.language.clone(),
        sidebar_workspaces_ratio: prefs.sidebar_workspaces_ratio,
        update_source: prefs.update_source,
        auto_check_updates: prefs.auto_check_updates,
        window_width: prefs.window_width,
        window_height: prefs.window_height,
        workspace_session_idle_days: prefs.workspace_session_idle_days,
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
    prefs.corner_radius = normalize_corner_radius(prefs.corner_radius);
    prefs.terminal_font_size = prefs.terminal_font_size.clamp(8.0, 32.0);
    prefs.ui_font_size = prefs.ui_font_size.clamp(11.0, 22.0);
    prefs.code_font_size = prefs.code_font_size.clamp(8.0, 32.0);
    prefs.sidebar_workspaces_ratio = prefs
        .sidebar_workspaces_ratio
        .clamp(MIN_SIDEBAR_WORKSPACES_RATIO, MAX_SIDEBAR_WORKSPACES_RATIO);
    prefs.language = crate::i18n::normalize(&prefs.language).to_string();
    prefs.workspace_session_idle_days =
        normalize_workspace_session_idle_days(prefs.workspace_session_idle_days);
    normalize_shortcuts(&mut prefs.shortcuts);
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
    let ui_font_family = crate::fonts::ui_font_family(&prefs.ui_font_family, cx);
    prefs.theme_package().apply(
        ui_font_family,
        prefs.ui_font_size,
        prefs.code_font_size,
        prefs.corner_radius.round() as usize,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_motion_reads_the_old_boolean_and_round_trips_modes() {
        let parse = |json: &str| serde_json::from_str::<StatusMotionMode>(json).unwrap();
        assert_eq!(parse("true"), StatusMotionMode::System);
        assert_eq!(parse("false"), StatusMotionMode::Off);
        for mode in [
            StatusMotionMode::System,
            StatusMotionMode::Always,
            StatusMotionMode::Off,
        ] {
            assert_eq!(parse(&serde_json::to_string(&mode).unwrap()), mode);
        }
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(persisted.status_motion, StatusMotionMode::System);
    }

    #[test]
    fn shortcut_reset_groups_leave_the_other_group_customized() {
        let mut shortcuts = default_shortcuts();
        shortcuts.insert("palette".to_string(), "Ctrl+Alt+P".to_string());
        shortcuts.insert("terminal_copy".to_string(), "Ctrl+Alt+C".to_string());

        reset_shortcut_group_in(&mut shortcuts, ShortcutGroup::Global);
        assert_eq!(
            shortcuts.get("palette").map(String::as_str),
            Some("Ctrl+Shift+P")
        );
        assert_eq!(
            shortcuts.get("terminal_copy").map(String::as_str),
            Some("Ctrl+Alt+C")
        );

        reset_shortcut_group_in(&mut shortcuts, ShortcutGroup::Terminal);
        assert_eq!(
            shortcuts.get("terminal_copy").map(String::as_str),
            Some("Ctrl+Shift+C")
        );
        assert_eq!(
            shortcuts.get("palette").map(String::as_str),
            Some("Ctrl+Shift+P")
        );
    }

    #[test]
    fn portable_state_lives_in_a_dot_cobdeck_beside_the_executable() {
        let root = std::env::temp_dir().join(format!(
            "cobdeck-state-dir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let exe_dir = root.join("program");
        let config_dir = root.join("config");
        let cwd = root.join("cwd");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let resolved = resolve_state_dir(None, Some(exe_dir.clone()), Some(config_dir), cwd);
        assert_eq!(resolved, exe_dir.join(cob_brand::HIDDEN_DIR));
        assert!(resolved.is_dir());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_explicit_state_dir_override_wins() {
        let root = std::env::temp_dir().join(format!(
            "cobdeck-state-override-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let override_dir = root.join("chosen");
        let resolved = resolve_state_dir(
            Some(override_dir.clone().into_os_string()),
            Some(root.join("program")),
            Some(root.join("config")),
            root.join("cwd"),
        );
        assert_eq!(resolved, override_dir);
        assert!(
            !resolved.exists(),
            "the resolver must not ignore a portable override"
        );
        let _ = std::fs::remove_dir_all(root);
    }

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
        assert_eq!(prefs.theme_package().id, crate::theme::DEFAULT_THEME_ID);
    }

    #[test]
    fn sidebar_section_ratio_defaults_for_older_prefs() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(
            persisted.sidebar_workspaces_ratio,
            DEFAULT_SIDEBAR_WORKSPACES_RATIO
        );
    }

    #[test]
    fn hidden_files_are_visible_by_default_for_new_and_existing_prefs() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert!(persisted.show_hidden_files);
        assert!(Prefs::default().show_hidden_files);
    }

    #[test]
    fn update_source_defaults_to_gitee_and_persists_github() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(persisted.update_source, UpdateSource::Gitee);
        assert_eq!(Prefs::default().update_source, UpdateSource::Gitee);

        let persisted: PersistedPrefs =
            serde_json::from_str(r#"{"update_source":"github"}"#).unwrap();
        assert_eq!(persisted.update_source, UpdateSource::Github);
    }

    #[test]
    fn automatic_update_checks_default_to_enabled() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert!(persisted.auto_check_updates);
        assert!(Prefs::default().auto_check_updates);

        let persisted: PersistedPrefs =
            serde_json::from_str(r#"{"auto_check_updates":false}"#).unwrap();
        assert!(!persisted.auto_check_updates);
    }

    #[test]
    fn cursor_navigation_defaults_on_and_persists_off() {
        let mut persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert!(persisted.cursor_navigation && Prefs::default().cursor_navigation);
        persisted.cursor_navigation = false;
        let saved = serde_json::to_string(&persisted).unwrap();
        assert!(!serde_json::from_str::<PersistedPrefs>(&saved).unwrap().cursor_navigation);
    }

    #[test]
    fn preview_tabs_are_enabled_by_default_for_new_and_existing_prefs() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert!(persisted.preview_tabs);
        assert!(Prefs::default().preview_tabs);
    }

    #[test]
    fn default_chat_agent_is_optional_and_persisted_by_id() {
        let mut prefs: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs.default_chat_agent, "");
        assert_eq!(Prefs::default().default_chat_agent, "");
        prefs.default_chat_agent = "codex".into();
        let bytes = serde_json::to_vec(&prefs).unwrap();
        let restored: PersistedPrefs = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored.default_chat_agent, "codex");
    }

    #[test]
    fn diff_layout_defaults_to_split_and_respects_saved_unified() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(persisted.diff_mode, DiffViewMode::Split);
        assert_eq!(Prefs::default().diff_mode, DiffViewMode::Split);

        let persisted: PersistedPrefs = serde_json::from_str(r#"{"diff_mode":"unified"}"#).unwrap();
        assert_eq!(persisted.diff_mode, DiffViewMode::Unified);
    }

    #[test]
    fn autosave_uses_the_01_delay_default_for_new_and_existing_prefs() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(persisted.auto_save, AutoSaveMode::AfterDelay);
        assert_eq!(Prefs::default().auto_save, AutoSaveMode::AfterDelay);
        assert_eq!(AUTO_SAVE_DELAY_MS, 350);
    }

    #[test]
    fn corner_radius_has_one_default_and_is_clamped() {
        let persisted: PersistedPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(persisted.corner_radius, DEFAULT_CORNER_RADIUS);
        assert_eq!(normalize_corner_radius(-5.0), MIN_CORNER_RADIUS);
        assert_eq!(normalize_corner_radius(99.0), MAX_CORNER_RADIUS);
        assert_eq!(normalize_corner_radius(f32::NAN), DEFAULT_CORNER_RADIUS);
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

    #[test]
    fn default_font_sizes_start_aligned_at_14() {
        let prefs = Prefs::default();
        assert_eq!(prefs.ui_font_size, 14.0);
        assert_eq!(prefs.code_font_size, 14.0);
        assert_eq!(prefs.terminal_font_size, 14.0);
    }

    #[test]
    fn an_empty_terminal_font_resolves_to_the_bundled_nerd_font() {
        let resolved = terminal_font_family(&Prefs::default(), crate::fonts::family());
        assert_eq!(resolved.as_ref(), crate::fonts::BUNDLED_FONT_FAMILY);
    }

    #[test]
    fn an_explicit_terminal_font_is_preserved() {
        let prefs = Prefs {
            terminal_font_family: "Consolas".to_string(),
            ..Default::default()
        };
        assert_eq!(
            terminal_font_family(&prefs, crate::fonts::family()).as_ref(),
            "Consolas"
        );
    }

    fn keystroke(control: bool, shift: bool, key: &str) -> gpui_kit::Keystroke {
        gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control,
                shift,
                ..Default::default()
            },
            key: key.to_string(),
            key_char: None,
        }
    }

    #[test]
    fn fresh_terminal_defaults_match_the_01_policy() {
        let prefs = Prefs::default();
        assert_eq!(
            prefs.shortcuts.get("palette").map(String::as_str),
            Some("Ctrl+Shift+P")
        );
        assert_eq!(
            prefs.shortcuts.get("settings").map(String::as_str),
            Some("Ctrl+,")
        );
        assert_eq!(
            prefs.shortcuts.get("terminal_paste").map(String::as_str),
            Some("Ctrl+V")
        );
        assert_eq!(
            prefs.shortcuts.get("next_tab").map(String::as_str),
            Some("Ctrl+→")
        );
        assert_eq!(
            prefs.shortcuts.get("prev_tab").map(String::as_str),
            Some("Ctrl+←")
        );
        assert_eq!(
            prefs.shortcuts.get("toggle_pane_zoom").map(String::as_str),
            Some("Ctrl+M")
        );
        assert_eq!(
            prefs
                .shortcuts
                .get("open_pane_workspace")
                .map(String::as_str),
            Some("Ctrl+Shift+O")
        );
        assert!(prefs.multi_host_window);
        assert_eq!(
            prefs.terminal_selection,
            TerminalSelectionAction::CopyAndKeep
        );
        assert_eq!(
            prefs.terminal_right_click,
            TerminalRightClickAction::CopyOrPaste
        );
        assert_eq!(prefs.terminal_middle_click, TerminalMiddleClickAction::None);
        assert!(!prefs.default_terminal_line_timestamps);
        assert_eq!(
            prefs
                .shortcuts
                .get("terminal_beginning_of_line")
                .map(String::as_str),
            Some("Ctrl+A")
        );
        assert_eq!(
            prefs
                .shortcuts
                .get("terminal_delete_to_start")
                .map(String::as_str),
            Some("Ctrl+U")
        );
    }

    #[test]
    fn directional_split_shortcuts_use_shift_only_for_right_and_down() {
        let shortcuts = default_shortcuts();
        assert!(!shortcuts.contains_key("split_left"));
        assert!(!shortcuts.contains_key("split_up"));
        assert_eq!(
            shortcuts.get("split_right").map(String::as_str),
            Some("Ctrl+Shift+→")
        );
        assert_eq!(
            shortcuts.get("split_down").map(String::as_str),
            Some("Ctrl+Shift+↓")
        );
        assert_eq!(
            matching_app_shortcut(&shortcuts, &keystroke(true, true, "right")),
            Some("split_right")
        );
        assert_eq!(
            matching_app_shortcut(&shortcuts, &keystroke(true, true, "down")),
            Some("split_down")
        );
    }

    #[test]
    fn split_default_migration_updates_old_keys_and_drops_left_and_up() {
        let mut persisted = PersistedPrefs {
            defaults_version: 1,
            ..Default::default()
        };
        for (action, chord) in [
            ("split_left", "Ctrl+Alt+Shift+←"),
            ("split_right", "Ctrl+Alt+Shift+→"),
            ("split_up", "Ctrl+Alt+Shift+↑"),
            ("split_down", "Ctrl+Alt+Shift+↓"),
        ] {
            persisted
                .shortcuts
                .insert(action.to_string(), chord.to_string());
        }

        migrate_persisted_defaults(&mut persisted);
        normalize_shortcuts(&mut persisted.shortcuts);

        assert!(!persisted.shortcuts.contains_key("split_left"));
        assert!(!persisted.shortcuts.contains_key("split_up"));
        assert_eq!(
            persisted.shortcuts.get("split_right").map(String::as_str),
            Some("Ctrl+Shift+→")
        );
        assert_eq!(
            persisted.shortcuts.get("split_down").map(String::as_str),
            Some("Ctrl+Shift+↓")
        );
    }

    #[test]
    fn close_pane_uses_ctrl_shift_x_and_migrates_the_legacy_default() {
        let shortcuts = default_shortcuts();
        assert_eq!(
            matching_app_shortcut(&shortcuts, &keystroke(true, true, "x")),
            Some("close_pane")
        );

        let mut persisted = PersistedPrefs {
            defaults_version: 2,
            ..Default::default()
        };
        persisted
            .shortcuts
            .insert("close_pane".to_string(), "Ctrl+Alt+Shift+W".to_string());
        migrate_persisted_defaults(&mut persisted);

        assert_eq!(
            persisted.shortcuts.get("close_pane").map(String::as_str),
            Some("Ctrl+Shift+X")
        );
    }

    #[test]
    fn one_time_default_migration_updates_old_values_and_keeps_custom_chords() {
        let mut persisted = PersistedPrefs {
            defaults_version: 0,
            terminal_selection: Some(TerminalSelectionAction::CopyAndClear),
            terminal_right_click: TerminalRightClickAction::Paste,
            multi_host_window: false,
            ..Default::default()
        };
        persisted
            .shortcuts
            .insert("settings".to_string(), "Ctrl+Shift+O".to_string());
        persisted
            .shortcuts
            .insert("terminal_paste".to_string(), "Ctrl+Shift+V".to_string());
        persisted
            .shortcuts
            .insert("toggle_pane_zoom".to_string(), "Ctrl+Shift+M".to_string());
        persisted
            .shortcuts
            .insert("palette".to_string(), "Ctrl+Alt+P".to_string());

        migrate_persisted_defaults(&mut persisted);

        assert_eq!(persisted.defaults_version, PREFERENCES_DEFAULTS_VERSION);
        assert_eq!(
            persisted.shortcuts.get("settings").map(String::as_str),
            Some("Ctrl+,")
        );
        assert_eq!(
            persisted
                .shortcuts
                .get("terminal_paste")
                .map(String::as_str),
            Some("Ctrl+V")
        );
        assert_eq!(
            persisted.shortcuts.get("palette").map(String::as_str),
            Some("Ctrl+Alt+P")
        );
        assert_eq!(
            persisted
                .shortcuts
                .get("toggle_pane_zoom")
                .map(String::as_str),
            Some("Ctrl+M")
        );
        assert_eq!(
            persisted.terminal_selection,
            Some(TerminalSelectionAction::CopyAndKeep)
        );
        assert_eq!(
            persisted.terminal_right_click,
            TerminalRightClickAction::CopyOrPaste
        );
        assert!(persisted.multi_host_window);
    }

    #[test]
    fn app_shortcuts_match_the_current_profile_only() {
        let mut shortcuts = default_shortcuts();
        shortcuts.insert("palette".to_string(), "Ctrl+Alt+P".to_string());
        let rebound = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                alt: true,
                ..Default::default()
            },
            key: "p".to_string(),
            key_char: None,
        };
        assert_eq!(matching_app_shortcut(&shortcuts, &rebound), Some("palette"));
        assert_eq!(
            matching_app_shortcut(&shortcuts, &keystroke(true, true, "p")),
            None,
            "the old default stops matching after the shortcut is rebound"
        );
    }

    #[test]
    fn legacy_terminal_only_profiles_gain_app_shortcuts_without_losing_custom_chords() {
        let mut shortcuts = default_terminal_shortcuts();
        shortcuts.insert("terminal_copy".to_string(), "Ctrl+Alt+C".to_string());
        normalize_shortcuts(&mut shortcuts);

        assert_eq!(
            shortcuts.get("terminal_copy").map(String::as_str),
            Some("Ctrl+Alt+C")
        );
        assert_eq!(
            shortcuts.get("palette").map(String::as_str),
            Some("Ctrl+Shift+P")
        );
        assert_eq!(
            shortcuts.len(),
            APP_SHORTCUT_ACTIONS.len()
                + PANE_SHORTCUT_ACTIONS.len()
                + TERMINAL_SHORTCUT_ACTIONS.len()
        );
    }

    #[test]
    fn shortcut_conflicts_are_scoped_to_the_focused_surface() {
        let mut shortcuts = default_shortcuts();
        shortcuts.insert("new_tab".to_string(), "Ctrl+Shift+P".to_string());
        assert!(shortcut_conflict(&shortcuts, "palette"));
        assert!(shortcut_conflict(&shortcuts, "new_tab"));

        shortcuts.insert("terminal_paste".to_string(), "Ctrl+Shift+V".to_string());
        assert!(
            !shortcut_conflict(&shortcuts, "markdown_preview"),
            "the same chord can serve the Markdown editor and terminal contexts"
        );
        assert!(!shortcut_conflict(&shortcuts, "terminal_paste"));

        let mut shortcuts = default_shortcuts();
        shortcuts.insert("terminal_paste".to_string(), "Ctrl+M".to_string());
        assert!(
            shortcut_conflict(&shortcuts, "toggle_pane_zoom"),
            "pane actions share the terminal settings and conflict scope"
        );
        assert!(shortcut_conflict(&shortcuts, "terminal_paste"));

        shortcuts.insert("terminal_copy".to_string(), "Ctrl+Shift+→".to_string());
        assert!(shortcut_conflict(&shortcuts, "split_right"));
    }

    #[test]
    fn directional_shortcuts_use_arrows_and_accept_legacy_names() {
        assert_eq!(format_shortcut(&keystroke(true, false, "left")), "Ctrl+←");
        assert_eq!(format_shortcut(&keystroke(true, false, "right")), "Ctrl+→");

        let mut shortcuts = default_shortcuts();
        shortcuts.insert("prev_tab".to_string(), "Ctrl+Left".to_string());
        shortcuts.insert("next_tab".to_string(), "Ctrl+Right".to_string());
        normalize_shortcuts(&mut shortcuts);
        assert_eq!(
            shortcuts.get("prev_tab").map(String::as_str),
            Some("Ctrl+←")
        );
        assert_eq!(
            shortcuts.get("next_tab").map(String::as_str),
            Some("Ctrl+→")
        );
        assert_eq!(
            matching_app_shortcut(&shortcuts, &keystroke(true, false, "right")),
            Some("next_tab")
        );
    }

    #[test]
    fn legacy_pane_focus_shortcuts_split_into_previous_and_next() {
        let mut shortcuts = default_shortcuts();
        shortcuts.remove("focus_prev_pane");
        shortcuts.remove("focus_next_pane");
        shortcuts.insert("focus_pane".to_string(), "Ctrl+Alt+F".to_string());
        normalize_shortcuts(&mut shortcuts);

        assert!(!shortcuts.contains_key("focus_pane"));
        assert_eq!(
            shortcuts.get("focus_prev_pane").map(String::as_str),
            Some("Ctrl+Alt+←")
        );
        assert_eq!(
            shortcuts.get("focus_next_pane").map(String::as_str),
            Some("Ctrl+Alt+F")
        );

        shortcuts.remove("focus_prev_pane");
        shortcuts.remove("focus_next_pane");
        shortcuts.insert("focus_pane".to_string(), "Ctrl+Alt+Tab".to_string());
        normalize_shortcuts(&mut shortcuts);
        assert_eq!(
            shortcuts.get("focus_prev_pane").map(String::as_str),
            Some("Ctrl+Alt+←")
        );
        assert_eq!(
            shortcuts.get("focus_next_pane").map(String::as_str),
            Some("Ctrl+Alt+→")
        );
    }

    #[test]
    fn legacy_copy_on_select_migrates_without_changing_behavior() {
        assert_eq!(
            migrate_terminal_selection(None, Some(true)),
            TerminalSelectionAction::CopyAndKeep
        );
        assert_eq!(
            migrate_terminal_selection(None, Some(false)),
            TerminalSelectionAction::KeepOnly
        );
        assert_eq!(
            migrate_terminal_selection(None, None),
            TerminalSelectionAction::CopyAndKeep
        );
        assert_eq!(
            migrate_terminal_selection(Some(TerminalSelectionAction::CopyAndKeep), Some(false)),
            TerminalSelectionAction::CopyAndKeep,
            "the new explicit policy wins over the legacy boolean"
        );
    }

    #[test]
    fn terminal_shortcuts_match_modifiers_and_keys() {
        let shortcuts = default_terminal_shortcuts();
        assert_eq!(
            matching_terminal_shortcut(&shortcuts, &keystroke(true, false, "c")),
            None,
            "plain Ctrl+C stays with the shell"
        );
        assert_eq!(
            matching_terminal_shortcut(&shortcuts, &keystroke(true, true, "c")),
            Some("terminal_copy")
        );
        assert_eq!(
            matching_terminal_shortcut(&shortcuts, &keystroke(true, false, "v")),
            Some("terminal_paste")
        );
        assert_eq!(
            matching_app_shortcut(&default_shortcuts(), &keystroke(true, false, "m")),
            Some("toggle_pane_zoom")
        );
        assert_eq!(
            matching_terminal_shortcut(&shortcuts, &keystroke(true, false, "u")),
            Some("terminal_delete_to_start")
        );
        assert_eq!(
            matching_app_shortcut(&default_shortcuts(), &keystroke(true, false, "right")),
            Some("next_tab")
        );
        assert_eq!(
            matching_app_shortcut(&default_shortcuts(), &keystroke(true, false, "left")),
            Some("prev_tab")
        );
        let timestamps = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                alt: true,
                ..Default::default()
            },
            key: "t".to_string(),
            key_char: None,
        };
        assert_eq!(
            matching_app_shortcut(&default_shortcuts(), &timestamps),
            Some("toggle_line_timestamps")
        );
    }

    #[test]
    fn a_rebound_terminal_shortcut_replaces_the_default_chord() {
        let mut shortcuts = default_terminal_shortcuts();
        shortcuts.insert("terminal_copy".to_string(), "Ctrl+Alt+C".to_string());
        assert_eq!(
            matching_terminal_shortcut(&shortcuts, &keystroke(true, true, "c")),
            None,
            "the old default no longer matches after rebinding"
        );
        let rebound = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                alt: true,
                ..Default::default()
            },
            key: "c".to_string(),
            key_char: None,
        };
        assert_eq!(
            matching_terminal_shortcut(&shortcuts, &rebound),
            Some("terminal_copy")
        );
    }

    #[test]
    fn terminal_title_buttons_default_to_every_action_with_zoom_pinned_first() {
        assert_eq!(default_terminal_title_buttons(), ALL_TERMINAL_TITLE_BUTTONS);
        assert_eq!(
            normalize_terminal_title_buttons([
                TerminalTitleButton::Close,
                TerminalTitleButton::Zoom,
                TerminalTitleButton::SplitRight,
                TerminalTitleButton::Close,
            ]),
            vec![
                TerminalTitleButton::Zoom,
                TerminalTitleButton::Close,
                TerminalTitleButton::SplitRight,
            ]
        );
        assert!(
            normalize_terminal_title_buttons(Vec::new()).is_empty(),
            "an empty selection must remain valid"
        );
    }
}
