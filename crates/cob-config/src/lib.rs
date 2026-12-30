//! User settings: language, theme, editor/terminal font size, disabled agents,
//! custom agent definitions, shortcut overrides and the Explorer/Editor/Search/
//! SCM option groups that mirror VS Code's defaults.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use cob_agent::{AgentDefinition, normalize_list};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    En,
    #[default]
    Zh,
}

/// How the editor and diff surface occupies the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorMode {
    /// Keep the editor as a resizable column between the pane well and dock.
    Classic,
    /// Float the editor over the pane without changing the pane's layout width.
    #[default]
    Drawer,
}

/// What happens when a mouse drag finishes selecting terminal text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TerminalSelectionAction {
    /// Copy the selection and clear the highlight.
    CopyAndClear,
    /// Copy the selection but keep it available for a later right-click action.
    #[default]
    CopyAndKeep,
    /// Leave the selection highlighted and wait for an explicit copy action.
    KeepOnly,
}

/// What a right-click does when it is not owned by a mouse-aware program.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TerminalRightClickAction {
    /// Paste the clipboard.
    Paste,
    /// Copy a non-empty selection, or paste when nothing useful is selected.
    #[default]
    CopyOrPaste,
    /// Open the same context menu as a right-click on the pane title.
    ShowMenu,
    /// Focus the terminal but do not copy or paste.
    None,
}

/// What a middle click does when it is not owned by a mouse-aware program.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TerminalMiddleClickAction {
    /// Do not paste or copy. This preserves the behavior before the setting.
    #[default]
    None,
    /// Paste the clipboard.
    Paste,
    /// Copy a non-empty selection, or paste when nothing useful is selected.
    CopyOrPaste,
}

/// Which family CobDeck should use for a text surface.
///
/// `Auto` follows the theme for code text and the platform UI font for chrome.
/// `Bundled` explicitly selects the embedded Nerd Font, while `System` names
/// an installed family without copying or installing it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontChoice {
    #[default]
    Auto,
    Bundled,
    System(String),
}

impl FontChoice {
    pub fn system(family: impl Into<String>) -> Self {
        let family = family.into().trim().to_string();
        if family.is_empty() {
            Self::Auto
        } else {
            Self::System(family)
        }
    }

    pub fn system_name(&self) -> Option<&str> {
        match self {
            Self::System(family) => Some(family),
            Self::Auto | Self::Bundled => None,
        }
    }
}

fn normalize_font_choice(choice: FontChoice) -> FontChoice {
    match choice {
        FontChoice::System(family) => FontChoice::system(family),
        choice => choice,
    }
}

/// Theme file ids are shared with the theme catalogue without making settings
/// depend on the catalogue's palette and loading implementation.
pub use cob_brand::ThemeId;

impl Language {
    pub fn label(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Zh => "中文",
        }
    }
}

// -- option groups ---------------------------------------------------------
//
// These mirror the small set of VS Code settings CobDeck actually implements.
// Every group is `#[serde(default)]`, so a `settings.json` written by an older
// build keeps loading after a new field is added.

/// Explorer sort order. The desktop layer maps this onto
/// `cob_explorer::SortOrder`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExplorerSortOrder {
    /// Folders first, then files, both by name.
    #[default]
    Default,
    /// Files and folders interleaved by name.
    Mixed,
    /// Files before folders, both by name.
    FilesFirst,
    /// Folders first, then files by extension.
    Type,
    /// Folders first, then files by modification time.
    Modified,
}

impl ExplorerSortOrder {
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::Mixed,
        Self::FilesFirst,
        Self::Type,
        Self::Modified,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Mixed => "mixed",
            Self::FilesFirst => "files-first",
            Self::Type => "type",
            Self::Modified => "modified",
        }
    }
}

/// How a paste that would collide with an existing name is disambiguated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IncrementalNaming {
    /// `name copy.ext`, then `name copy 2.ext`.
    #[default]
    Simple,
    /// `name copy.ext`, then `name copy 2.ext`, never reusing a suffix.
    Smart,
    /// Ask the user instead of renaming.
    Disabled,
}

/// When dirty editor buffers are written back to disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutoSaveMode {
    /// Never save automatically; the user runs Save.
    Off,
    /// Save after `auto_save_delay_ms` without typing. CobDeck's historical
    /// default; VS Code's desktop default is `off`.
    #[default]
    AfterDelay,
    /// Save when the editor loses focus.
    OnFocusChange,
    /// Save when the window loses focus.
    OnWindowChange,
}

/// Where Git places untracked files in the SCM view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UntrackedChanges {
    /// Untracked files appear in Changes (VS Code's default).
    #[default]
    Mixed,
    /// A dedicated Untracked Changes group.
    Separate,
    /// Do not show untracked files.
    Hidden,
}

/// Which changes smart commit includes when the index is empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SmartCommitChanges {
    /// Stage every change, including untracked files.
    #[default]
    All,
    /// Stage tracked changes only.
    Tracked,
}

/// What to run after a successful commit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PostCommitCommand {
    #[default]
    None,
    Push,
    Sync,
}

/// One `explorer.fileNesting.patterns` entry.
///
/// `parent` is a file-name glob; its first `*` becomes `${capture}` inside
/// `children`. `children` is a comma separated list, matching VS Code's syntax
/// (for example `"${capture}.js, ${capture}.d.ts"`). Rules are applied in
/// array order: the first parent pattern that matches a file wins.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FileNestingPattern {
    pub parent: String,
    pub children: String,
}

/// One `explorer.badges` entry: a glob and the label painted next to a file.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExplorerBadgeRule {
    /// File-name glob, or a workspace-relative path glob when it contains `/`.
    pub pattern: String,
    pub label: String,
    /// `#rgb` or `#rrggbb`; `None` uses the theme accent.
    pub color: Option<String>,
}

/// The default nesting rules, mirroring VS Code's built-in set. They only take
/// effect when `explorer.file_nesting` is enabled.
pub fn default_file_nesting_patterns() -> Vec<FileNestingPattern> {
    [
        ("*.ts", "${capture}.js"),
        (
            "*.js",
            "${capture}.js.map, ${capture}.min.js, ${capture}.d.ts",
        ),
        ("*.jsx", "${capture}.js"),
        ("*.tsx", "${capture}.ts"),
        ("tsconfig.json", "tsconfig.*.json"),
        (
            "package.json",
            "package-lock.json, yarn.lock, pnpm-lock.yaml, bun.lockb, bun.lock",
        ),
    ]
    .into_iter()
    .map(|(parent, children)| FileNestingPattern {
        parent: parent.to_string(),
        children: children.to_string(),
    })
    .collect()
}

/// Explorer/FILES behavior.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ExplorerSettings {
    /// Allow dragging rows inside the tree.
    pub enable_drag_and_drop: bool,
    /// Collapse single-child directory chains into one row.
    pub compact_folders: bool,
    pub sort_order: ExplorerSortOrder,
    /// Show aggregated Git decorations in the tree.
    pub decorations: bool,
    pub incremental_naming: IncrementalNaming,
    /// Group related files under a parent file (VS Code `fileNesting`).
    pub file_nesting: bool,
    /// Start nested groups expanded (`fileNesting.expand`).
    pub file_nesting_expand: bool,
    pub file_nesting_patterns: Vec<FileNestingPattern>,
    /// User-defined file badges, painted before the Git status letter.
    pub badges: Vec<ExplorerBadgeRule>,
    pub show_hidden: bool,
}

impl Default for ExplorerSettings {
    fn default() -> Self {
        Self {
            enable_drag_and_drop: true,
            compact_folders: false,
            sort_order: ExplorerSortOrder::Default,
            decorations: true,
            incremental_naming: IncrementalNaming::Simple,
            file_nesting: false,
            file_nesting_expand: true,
            file_nesting_patterns: default_file_nesting_patterns(),
            badges: Vec::new(),
            show_hidden: false,
        }
    }
}

/// Editor/tab behavior.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub auto_save: AutoSaveMode,
    /// Delay for [`AutoSaveMode::AfterDelay`]. Kept at CobDeck's historical
    /// 350 ms so existing users see no change.
    pub auto_save_delay_ms: u64,
    /// Restore open editors and the active file when a workspace is selected.
    pub restore_open_editors: bool,
    pub find_regex: bool,
    pub find_preserve_case: bool,
    /// Write dirty buffers to `backups/` on exit and restore them next launch.
    pub hot_exit: bool,
    /// Detect UTF-8 BOM / UTF-16 and keep the original encoding on save.
    pub detect_encoding: bool,
    /// Close a clean editor when its file is deleted outside the app.
    pub close_on_file_delete: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            auto_save: AutoSaveMode::AfterDelay,
            auto_save_delay_ms: 350,
            restore_open_editors: true,
            find_regex: false,
            find_preserve_case: false,
            hot_exit: true,
            detect_encoding: true,
            close_on_file_delete: false,
        }
    }
}

/// Content-search behavior. `include`/`exclude` are separate from the
/// Explorer's `exclude`, matching VS Code's `search.exclude`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub preserve_case: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub context_lines: usize,
    /// Maximum number of matches returned. `0` means unlimited.
    pub max_results: usize,
    pub multiline: bool,
    /// Fold case only when the pattern has no uppercase character.
    pub smart_case: bool,
    pub show_line_numbers: bool,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            regex: false,
            preserve_case: false,
            include: Vec::new(),
            exclude: Vec::new(),
            context_lines: 0,
            max_results: 2000,
            multiline: false,
            smart_case: false,
            show_line_numbers: false,
        }
    }
}

/// SCM/Git behavior and commit-message validation limits.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ScmSettings {
    pub untracked_changes: UntrackedChanges,
    pub always_show_staged: bool,
    pub open_diff_on_click: bool,
    pub enable_smart_commit: bool,
    pub smart_commit_changes: SmartCommitChanges,
    pub input_validation: bool,
    /// Maximum total commit message length.
    pub input_validation_length: usize,
    /// Maximum first-line (subject) length.
    pub input_validation_subject_length: usize,
    pub auto_refresh: bool,
    pub auto_fetch: bool,
    pub post_commit_command: PostCommitCommand,
    /// Discard of an untracked file moves it to the system trash when the
    /// backend supports it.
    pub discard_untracked_to_trash: bool,
    pub always_sign_off: bool,
    /// Keep the most recent commit messages for the input history dropdown.
    pub commit_history_limit: usize,
}

impl Default for ScmSettings {
    fn default() -> Self {
        Self {
            untracked_changes: UntrackedChanges::Mixed,
            always_show_staged: false,
            open_diff_on_click: true,
            enable_smart_commit: false,
            smart_commit_changes: SmartCommitChanges::All,
            input_validation: true,
            input_validation_length: 72,
            input_validation_subject_length: 50,
            auto_refresh: true,
            auto_fetch: false,
            post_commit_command: PostCommitCommand::None,
            discard_untracked_to_trash: true,
            always_sign_off: false,
            commit_history_limit: 100,
        }
    }
}

/// Deserialization always runs [`AppSettings::normalize`] through
/// [`AppSettingsRaw`], so a value parsed from disk can never be less valid than
/// one produced by the UI. Explicit `normalize()` calls remain for values built
/// in code (tests, defaults, programmatic edits).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "AppSettingsRaw")]
pub struct AppSettings {
    #[serde(default)]
    pub language: Language,
    #[serde(default)]
    pub theme: ThemeId,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    /// Window chrome, lists, editor and diff text scale with this size. It is
    /// the logical pixel size of `text_sm` (0.875 rem), so the default 14 is
    /// the app's existing UI density; the terminal keeps its own `font_size`.
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: f32,
    /// Per-machine base corner radius, in logical pixels. The default is
    /// [`DEFAULT_CORNER_RADIUS`], so a fresh install already uses one value.
    /// Every rounded surface follows it directly, so one control unifies
    /// buttons, fields, rows, cards and dialogs. The field stays optional only
    /// so a `null` written by an older build loads as the default instead of
    /// breaking the settings file; [`AppSettings::normalize`] turns `None` into
    /// the default.
    #[serde(default = "default_corner_radius")]
    pub corner_radius: Option<f32>,
    /// Terminal, editor and diff family. `Auto` keeps the theme's optional
    /// family and falls back to the embedded Nerd Font.
    #[serde(default)]
    pub code_font: FontChoice,
    /// Window chrome family. `Auto` uses the platform UI font.
    #[serde(default)]
    pub ui_font: FontChoice,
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
    /// One-time migration: the first run after the default window was made
    /// larger ignores the size saved by the previous build, so that change is
    /// visible without deleting `settings.json`.
    #[serde(default)]
    pub window_size_seeded: bool,
    /// Version of the first-run window size that last reseeded `window_width`/
    /// `window_height`. Bumped when the default changes, so an update can drop
    /// a stale saved size once without discarding a size the user chose later.
    #[serde(default)]
    pub window_size_version: u32,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    /// Height of the sidebar's workspace list (the sessions below take the
    /// rest). Split by a vertical drag handle; `sidebar_width` only controls
    /// the column width.
    #[serde(default = "default_sidebar_workspaces_height")]
    pub sidebar_workspaces_height: f32,
    #[serde(default = "default_editor_width")]
    pub editor_width: f32,
    /// Classic keeps the editor in the horizontal layout; drawer floats it over
    /// the pane so opening or closing it never resizes the terminal.
    #[serde(default)]
    pub editor_mode: EditorMode,
    /// Show the back/forward arrows in the title bar.
    #[serde(default = "default_navigation_enabled", rename = "navigation.enabled")]
    pub navigation_enabled: bool,
    #[serde(default = "default_dock_width")]
    pub dock_width: f32,
    /// Save SSH profiles after a successful connection. Passwords and key
    /// passphrases are encrypted by the platform before they reach disk.
    #[serde(default = "default_remember_ssh")]
    pub remember_ssh_sessions: bool,
    /// Connect another SSH host into the current remote window instead of
    /// opening a second window. Off keeps the one-window-one-host behaviour;
    /// connecting from a local window always opens a new remote window.
    #[serde(default = "default_multi_host_window")]
    pub multi_host_window: bool,
    /// Give up an SSH session after this much total silence from the server.
    /// `0` never disconnects for inactivity: the keepalive probe (every 30 s,
    /// three unanswered) still detects a dead link, so a healthy idle session
    /// can stay open indefinitely.
    #[serde(default)]
    pub ssh_inactivity_timeout_secs: u64,
    /// Allow a theme that declares `[material]` to paint a translucent window
    /// over the system backdrop (Windows Acrylic, macOS vibrancy). Off (the
    /// default) forces every theme to a solid window; on is inert for themes
    /// without the section.
    #[serde(default = "default_window_material")]
    pub window_material: bool,
    /// Keep the backdrop blurred while the window is translucent. Off leaves a
    /// clear (unblurred) translucency: the opacity slider alone decides what
    /// shows through, as ELYTerminal's blur switch does. Ignored while the
    /// window material is off.
    #[serde(default = "default_window_blur")]
    pub window_blur: bool,
    /// Windows 11 only: use the legacy `SetWindowCompositionAttribute`
    /// acrylic instead of the DWM system backdrop. On by default: its 1/255
    /// tint leaves the desktop almost uncoloured — the softer frost
    /// ELYTerminal shows — and the accent policy has no activation state, so an
    /// unfocused window keeps its blur, where Windows swaps the DWM system
    /// backdrop for a solid colour. Off keeps the system backdrop, which is
    /// GPU-composited and stays on the opaque flip path. Ignored on Windows 10
    /// (legacy is the only backend) and on other platforms.
    #[serde(default = "default_clear_acrylic")]
    pub clear_acrylic: bool,
    /// Per-machine override of the theme's `[material].window_alpha`, in
    /// [`MIN_WINDOW_OPACITY`]..=1.0. `None` follows the theme, which is what a
    /// fresh install shows; once the user moves the slider the value is the
    /// shared alpha for chrome, frosted panes and the editor until it is reset
    /// to the theme. Only effective while `window_material` is on and the theme
    /// declares `[material]`.
    #[serde(default)]
    pub window_opacity: Option<f32>,
    /// Also let the terminal panes tint over the system backdrop. Effective
    /// only while `window_material` is on and the theme declares `[material]`.
    /// Off by default because terminal text sits directly on the surface.
    #[serde(default)]
    pub frosted_panes: bool,
    /// Let the file editor tint over the system backdrop independently of the
    /// terminal panes. Effective only while `window_material` is on and the
    /// theme declares `[material]`; the fullscreen editor keeps an opaque
    /// background because it covers live content GPUI cannot blur.
    #[serde(default)]
    pub frosted_editor: bool,
    /// Copy behavior after a terminal mouse selection. Keeping the highlight
    /// lets the right-click action distinguish copy from paste.
    #[serde(default)]
    pub terminal_selection: TerminalSelectionAction,
    /// Right-click behavior when the running program has not requested mouse
    /// reporting.
    #[serde(default)]
    pub terminal_right_click: TerminalRightClickAction,
    /// Middle-click behavior when mouse reporting is off.
    #[serde(default)]
    pub terminal_middle_click: TerminalMiddleClickAction,
    #[serde(default)]
    pub explorer: ExplorerSettings,
    #[serde(default)]
    pub editor: EditorSettings,
    #[serde(default)]
    pub search: SearchSettings,
    #[serde(default)]
    pub scm: ScmSettings,
}

/// Field-for-field mirror of [`AppSettings`] used only by serde. It exists so
/// the `from` conversion runs normalization for every deserialization,
/// including `serde_json::from_value` in the multi-window merge.
#[derive(Deserialize)]
struct AppSettingsRaw {
    #[serde(default)]
    language: Language,
    #[serde(default)]
    theme: ThemeId,
    #[serde(default = "default_font_size")]
    font_size: f32,
    #[serde(default = "default_ui_font_size")]
    ui_font_size: f32,
    #[serde(default = "default_corner_radius")]
    corner_radius: Option<f32>,
    #[serde(default)]
    code_font: FontChoice,
    #[serde(default)]
    ui_font: FontChoice,
    #[serde(default)]
    disabled_agents: Vec<String>,
    #[serde(default)]
    agents: Vec<AgentDefinition>,
    #[serde(default)]
    shortcuts: BTreeMap<String, String>,
    #[serde(default)]
    window_width: Option<f32>,
    #[serde(default)]
    window_height: Option<f32>,
    #[serde(default)]
    window_size_seeded: bool,
    #[serde(default)]
    window_size_version: u32,
    #[serde(default = "default_sidebar_width")]
    sidebar_width: f32,
    #[serde(default = "default_sidebar_workspaces_height")]
    sidebar_workspaces_height: f32,
    #[serde(default = "default_editor_width")]
    editor_width: f32,
    #[serde(default)]
    editor_mode: EditorMode,
    #[serde(default = "default_navigation_enabled", rename = "navigation.enabled")]
    navigation_enabled: bool,
    #[serde(default = "default_dock_width")]
    dock_width: f32,
    #[serde(default = "default_remember_ssh")]
    remember_ssh_sessions: bool,
    #[serde(default = "default_multi_host_window")]
    multi_host_window: bool,
    #[serde(default)]
    ssh_inactivity_timeout_secs: u64,
    #[serde(default = "default_window_material")]
    window_material: bool,
    #[serde(default = "default_window_blur")]
    window_blur: bool,
    #[serde(default = "default_clear_acrylic")]
    clear_acrylic: bool,
    #[serde(default)]
    window_opacity: Option<f32>,
    #[serde(default)]
    frosted_panes: bool,
    #[serde(default)]
    frosted_editor: bool,
    #[serde(default)]
    terminal_selection: TerminalSelectionAction,
    #[serde(default)]
    terminal_right_click: TerminalRightClickAction,
    #[serde(default)]
    terminal_middle_click: TerminalMiddleClickAction,
    #[serde(default)]
    explorer: ExplorerSettings,
    #[serde(default)]
    editor: EditorSettings,
    #[serde(default)]
    search: SearchSettings,
    #[serde(default)]
    scm: ScmSettings,
}

impl From<AppSettingsRaw> for AppSettings {
    fn from(raw: AppSettingsRaw) -> Self {
        AppSettings {
            language: raw.language,
            theme: raw.theme,
            font_size: raw.font_size,
            ui_font_size: raw.ui_font_size,
            corner_radius: raw.corner_radius,
            code_font: raw.code_font,
            ui_font: raw.ui_font,
            disabled_agents: raw.disabled_agents,
            agents: raw.agents,
            shortcuts: raw.shortcuts,
            window_width: raw.window_width,
            window_height: raw.window_height,
            window_size_seeded: raw.window_size_seeded,
            window_size_version: raw.window_size_version,
            sidebar_width: raw.sidebar_width,
            sidebar_workspaces_height: raw.sidebar_workspaces_height,
            editor_width: raw.editor_width,
            editor_mode: raw.editor_mode,
            navigation_enabled: raw.navigation_enabled,
            dock_width: raw.dock_width,
            remember_ssh_sessions: raw.remember_ssh_sessions,
            multi_host_window: raw.multi_host_window,
            ssh_inactivity_timeout_secs: raw.ssh_inactivity_timeout_secs,
            window_material: raw.window_material,
            window_blur: raw.window_blur,
            clear_acrylic: raw.clear_acrylic,
            window_opacity: raw.window_opacity,
            frosted_panes: raw.frosted_panes,
            frosted_editor: raw.frosted_editor,
            terminal_selection: raw.terminal_selection,
            terminal_right_click: raw.terminal_right_click,
            terminal_middle_click: raw.terminal_middle_click,
            explorer: raw.explorer,
            editor: raw.editor,
            search: raw.search,
            scm: raw.scm,
        }
        .normalize()
    }
}

fn default_font_size() -> f32 {
    14.0
}

/// Reference UI font size. Relative UI sizes are written in rem units with a
/// 16 px base, and `text_sm` is 0.875 rem, so the window's scale factor is
/// `ui_font_size / DEFAULT_UI_FONT_SIZE`.
pub const DEFAULT_UI_FONT_SIZE: f32 = 14.0;
pub const MIN_UI_FONT_SIZE: f32 = 10.0;
pub const MAX_UI_FONT_SIZE: f32 = 20.0;
/// Bounds of the per-machine corner-radius override. `0` squares every
/// rounded surface; `24` is the roundest a UI control can be without losing
/// its shape.
pub const MIN_CORNER_RADIUS: f32 = 0.0;
pub const MAX_CORNER_RADIUS: f32 = 24.0;
/// The radius a fresh install starts with. Overrides the theme's declared
/// small radius, so the first launch already shows the unified value.
pub const DEFAULT_CORNER_RADIUS: f32 = 4.0;

fn default_corner_radius() -> Option<f32> {
    Some(DEFAULT_CORNER_RADIUS)
}
/// Size of one rem at the default UI font size. `text_sm` (0.875 rem) equals
/// [`DEFAULT_UI_FONT_SIZE`], which keeps the existing density untouched.
pub const UI_REM_BASE: f32 = 16.0;

fn default_ui_font_size() -> f32 {
    DEFAULT_UI_FONT_SIZE
}

fn default_sidebar_width() -> f32 {
    248.0
}

/// Height of the sidebar's workspace list when the user has not dragged the
/// section splitter. Also the value a double-click on the splitter restores.
pub const DEFAULT_SIDEBAR_WORKSPACES_HEIGHT: f32 = 160.0;

fn default_sidebar_workspaces_height() -> f32 {
    DEFAULT_SIDEBAR_WORKSPACES_HEIGHT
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

fn default_multi_host_window() -> bool {
    true
}

fn default_navigation_enabled() -> bool {
    false
}

/// Themes opt in with `[material]`, but the frosted window stays off until the
/// user turns it on: a fresh install reads solid, and the switch is the single
/// opt-in for the translucent material (performance, readability, remote
/// desktop).
fn default_window_material() -> bool {
    false
}

fn default_window_blur() -> bool {
    true
}

/// The legacy accent acrylic is what a fresh install shows on Windows 11
/// 22H2+: it is the softer frost (a 1/255 tint) and, unlike the DWM system
/// backdrop, it keeps blurring while the window is inactive. Off selects the
/// system backdrop for the cheaper flip-path material.
fn default_clear_acrylic() -> bool {
    true
}

/// The darkest the user may make the window. Below this the chrome stops being
/// readable over a bright wallpaper; a theme may still pick a darker value in
/// `[material]`, this bound only applies to the per-machine override.
pub const MIN_WINDOW_OPACITY: f32 = 0.3;

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: Language::Zh,
            theme: ThemeId::default(),
            font_size: default_font_size(),
            ui_font_size: default_ui_font_size(),
            corner_radius: default_corner_radius(),
            code_font: FontChoice::Auto,
            ui_font: FontChoice::Auto,
            disabled_agents: Vec::new(),
            agents: Vec::new(),
            shortcuts: default_shortcuts(),
            window_width: None,
            window_height: None,
            window_size_seeded: false,
            window_size_version: 0,
            sidebar_width: default_sidebar_width(),
            sidebar_workspaces_height: default_sidebar_workspaces_height(),
            editor_width: default_editor_width(),
            editor_mode: EditorMode::default(),
            navigation_enabled: default_navigation_enabled(),
            dock_width: default_dock_width(),
            remember_ssh_sessions: default_remember_ssh(),
            multi_host_window: default_multi_host_window(),
            // Never drop an idle SSH connection by default; the user picks a
            // timeout in Settings if they want the old one-hour safety net.
            ssh_inactivity_timeout_secs: 0,
            window_material: default_window_material(),
            window_blur: default_window_blur(),
            clear_acrylic: default_clear_acrylic(),
            window_opacity: None,
            frosted_panes: false,
            frosted_editor: false,
            terminal_selection: TerminalSelectionAction::default(),
            terminal_right_click: TerminalRightClickAction::default(),
            terminal_middle_click: TerminalMiddleClickAction::default(),
            explorer: ExplorerSettings::default(),
            editor: EditorSettings::default(),
            search: SearchSettings::default(),
            scm: ScmSettings::default(),
        }
    }
}

impl AppSettings {
    /// Return this value with every option clamped, trimmed and deduplicated.
    /// Deserialization and [`Self::save`] already apply the same repair; this
    /// is for values assembled in code.
    pub fn normalize(mut self) -> Self {
        self.normalize_in_place();
        self
    }

    fn normalize_in_place(&mut self) {
        self.font_size = self.font_size.clamp(10.0, 22.0);
        self.ui_font_size = self.ui_font_size.clamp(MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE);
        self.corner_radius = Some(
            self.corner_radius
                .unwrap_or(DEFAULT_CORNER_RADIUS)
                .clamp(MIN_CORNER_RADIUS, MAX_CORNER_RADIUS),
        );
        self.code_font = normalize_font_choice(std::mem::take(&mut self.code_font));
        self.ui_font = normalize_font_choice(std::mem::take(&mut self.ui_font));
        self.window_width = self.window_width.map(|width| width.clamp(760.0, 3840.0));
        self.window_height = self.window_height.map(|height| height.clamp(480.0, 2160.0));
        self.sidebar_width = self.sidebar_width.clamp(200.0, 360.0);
        // The renderer further clamps this against the window height so the
        // session list always keeps its minimum; this is the stored bound.
        self.sidebar_workspaces_height = self.sidebar_workspaces_height.clamp(96.0, 520.0);
        self.editor_width = self.editor_width.clamp(320.0, 1200.0);
        self.dock_width = self.dock_width.clamp(240.0, 560.0);
        self.window_opacity = self
            .window_opacity
            .map(|opacity| opacity.clamp(MIN_WINDOW_OPACITY, 1.0));
        self.agents = normalize_list(std::mem::take(&mut self.agents));
        self.disabled_agents.sort();
        self.disabled_agents.dedup();
        if self.shortcuts.is_empty() {
            self.shortcuts = default_shortcuts();
        } else {
            // Actions added in later versions get their default chord without
            // touching chords the user has customised. If the default chord is
            // already used by another action, add the action unbound: silently
            // binding two actions to one chord would make the dispatcher pick
            // whichever sorts first, and dropping the action would hide it
            // from the shortcut list.
            for (action, chord) in default_shortcuts() {
                if self.shortcuts.contains_key(&action) {
                    continue;
                }
                let chord = if self.shortcuts.values().any(|used| used == &chord) {
                    String::new()
                } else {
                    chord
                };
                self.shortcuts.insert(action, chord);
            }
        }
        // SSH is opened from the workspace menu and command palette. It no
        // longer has an application shortcut, so drop stale profiles too.
        self.shortcuts.remove("connect_ssh");
        self.editor.auto_save_delay_ms = self.editor.auto_save_delay_ms.clamp(50, 60_000);
        self.search.context_lines = self.search.context_lines.min(20);
        self.search.max_results = self.search.max_results.min(200_000);
        self.search.include = normalize_patterns(std::mem::take(&mut self.search.include));
        self.search.exclude = normalize_patterns(std::mem::take(&mut self.search.exclude));
        self.scm.input_validation_length = self.scm.input_validation_length.clamp(10, 500);
        self.scm.input_validation_subject_length = self
            .scm
            .input_validation_subject_length
            .clamp(10, self.scm.input_validation_length);
        self.scm.commit_history_limit = self.scm.commit_history_limit.clamp(1, 500);

        // Nesting rules keep their order (first match wins), so dedupe with a
        // set while preserving the array order.
        let mut seen_patterns = std::collections::BTreeSet::new();
        self.explorer.file_nesting_patterns =
            std::mem::take(&mut self.explorer.file_nesting_patterns)
                .into_iter()
                .map(|pattern| FileNestingPattern {
                    parent: pattern.parent.trim().to_string(),
                    children: pattern.children.trim().to_string(),
                })
                .filter(|pattern| !pattern.parent.is_empty() && !pattern.children.is_empty())
                .filter(|pattern| {
                    seen_patterns.insert((pattern.parent.clone(), pattern.children.clone()))
                })
                .collect();
        let mut seen_badges = std::collections::BTreeSet::new();
        self.explorer.badges = std::mem::take(&mut self.explorer.badges)
            .into_iter()
            .map(|badge| ExplorerBadgeRule {
                pattern: badge.pattern.trim().to_string(),
                label: badge.label.trim().to_string(),
                color: badge
                    .color
                    .map(|color| color.trim().to_string())
                    .filter(|color| !color.is_empty()),
            })
            .filter(|badge| !badge.pattern.is_empty() && !badge.label.is_empty())
            .filter(|badge| {
                seen_badges.insert((
                    badge.pattern.clone(),
                    badge.label.clone(),
                    badge.color.clone(),
                ))
            })
            .collect();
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
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(settings) => settings,
            Err(error) => {
                let (line, column) = (error.line(), error.column());
                match cob_persist::move_aside(path) {
                    Ok(backup) => log::warn!(
                        "invalid settings at {line}:{column}, moved to {}",
                        backup.display()
                    ),
                    Err(error) => log::warn!(
                        "invalid settings at {line}:{column}, cannot back up {}: {error}",
                        path.display()
                    ),
                }
                Self::default()
            }
        }
    }

    /// Normalize in place, then write. Taking `&mut self` keeps the value in
    /// memory identical to the file: a caller that edited fields directly
    /// cannot persist clamped values and keep unclamped ones.
    pub fn save(&mut self, path: &Path) -> Result<(), String> {
        self.normalize_in_place();
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        cob_persist::write_atomic(path, text.as_bytes()).map_err(|error| error.to_string())
    }

    /// Parse the current file for a merge, without the startup repair path.
    /// `None` means the file is missing or invalid; saving then must not treat
    /// the defaults as another window's settings.
    pub fn load_for_merge(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice::<Self>(&bytes).ok()
    }

    /// Keep fields another window changed while this window was open.
    ///
    /// `baseline` is the snapshot this window loaded (or last saved). A field
    /// that still equals the baseline was not touched here, so the value on
    /// disk wins; a field that differs is a local edit and is written.
    pub fn merge_foreign_changes(&mut self, disk: &Self, baseline: &Self) {
        let (Ok(disk), Ok(baseline), Ok(current)) = (
            serde_json::to_value(disk),
            serde_json::to_value(baseline),
            serde_json::to_value(&*self),
        ) else {
            return;
        };
        let (Some(mut merged), Some(baseline), Some(current)) = (
            disk.as_object().cloned(),
            baseline.as_object(),
            current.as_object(),
        ) else {
            return;
        };
        for (key, value) in current {
            if baseline.get(key) != Some(value) {
                merged.insert(key.clone(), value.clone());
            }
        }
        if let Ok(settings) = serde_json::from_value::<Self>(serde_json::Value::Object(merged)) {
            *self = settings;
        }
    }
}

/// Trim, drop empty and deduplicate a glob list while preserving order.
pub fn normalize_patterns(patterns: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    patterns
        .into_iter()
        .map(|pattern| pattern.trim().to_string())
        .filter(|pattern| !pattern.is_empty() && seen.insert(pattern.clone()))
        .collect()
}

pub fn settings_path(state_path: &Path) -> PathBuf {
    state_path.with_file_name("settings.json")
}

static DEFAULT_SHORTCUTS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    [
        // Not Ctrl+K: a focused terminal owns bare Ctrl+letter chords for
        // readline, so the palette could not be opened from a shell.
        ("palette", "Ctrl+Shift+P"),
        ("settings", "Ctrl+,"),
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
        ("go_back", "Alt+Left"),
        ("go_forward", "Alt+Right"),
        ("markdown_preview", "Ctrl+Shift+V"),
        ("format_document", "Shift+Alt+F"),
        ("find", "Ctrl+F"),
        ("replace", "Ctrl+H"),
        ("new_window", "Ctrl+Shift+N"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect()
});

pub fn default_shortcuts() -> BTreeMap<String, String> {
    DEFAULT_SHORTCUTS.clone()
}

pub fn shortcut_is_default(action: &str, chord: &str) -> bool {
    DEFAULT_SHORTCUTS
        .get(action)
        .is_some_and(|default| default.eq_ignore_ascii_case(chord))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_agent::AgentDefinition;

    #[test]
    fn defaults_are_normalized() {
        let settings = AppSettings::default().normalize();
        assert_eq!(settings.language, Language::Zh);
        assert_eq!(settings.theme, ThemeId::default());
        assert_eq!(
            settings.theme.as_str(),
            cob_brand::DEFAULT_THEME,
            "a fresh install starts on Dusk"
        );
        assert_eq!(settings.font_size, 14.0);
        assert_eq!(settings.ui_font_size, DEFAULT_UI_FONT_SIZE);
        assert_eq!(settings.sidebar_width, 248.0);
        assert_eq!(settings.sidebar_workspaces_height, 160.0);
        assert_eq!(settings.editor_width, 580.0);
        assert_eq!(settings.editor_mode, EditorMode::Drawer);
        assert!(
            settings.multi_host_window,
            "remote windows accept multiple hosts by default"
        );
        assert_eq!(settings.dock_width, 288.0);
        assert!(!settings.shortcuts.is_empty());
        assert!(
            !settings.window_material,
            "the frosted window is off until the user opts in"
        );
        assert!(
            settings.window_blur,
            "the frosted window blurs until the user turns it off"
        );
        assert!(
            !settings.frosted_panes,
            "terminal panes stay solid until the user opts in"
        );
        assert!(
            !settings.frosted_editor,
            "the editor stays solid until the user opts in"
        );
        assert_eq!(
            settings.terminal_selection,
            TerminalSelectionAction::CopyAndKeep
        );
        assert_eq!(
            settings.terminal_right_click,
            TerminalRightClickAction::CopyOrPaste
        );
        assert_eq!(
            settings.terminal_middle_click,
            TerminalMiddleClickAction::None
        );
        assert_eq!(
            settings
                .shortcuts
                .get("terminal_delete_to_start")
                .map(String::as_str),
            Some("Ctrl+U")
        );
        assert_eq!(
            settings
                .shortcuts
                .get("terminal_delete_to_end")
                .map(String::as_str),
            Some("Ctrl+K")
        );
        assert_eq!(
            settings.shortcuts.get("terminal_copy").map(String::as_str),
            Some("Ctrl+Shift+C")
        );
        assert_eq!(
            settings.shortcuts.get("terminal_paste").map(String::as_str),
            Some("Ctrl+V")
        );
        assert_eq!(
            settings.ssh_inactivity_timeout_secs, 0,
            "an idle SSH session is never dropped by default"
        );

        let clamped = AppSettings {
            sidebar_width: 10.0,
            sidebar_workspaces_height: 10.0,
            editor_width: 5000.0,
            dock_width: 10.0,
            ui_font_size: 4.0,
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(clamped.ui_font_size, MIN_UI_FONT_SIZE);
        assert_eq!(
            AppSettings {
                ui_font_size: 99.0,
                ..AppSettings::default()
            }
            .normalize()
            .ui_font_size,
            MAX_UI_FONT_SIZE
        );
        // The corner radius is an optional override: `None` follows the theme,
        // a number is clamped to the supported range.
        assert_eq!(
            AppSettings {
                corner_radius: Some(-4.0),
                ..AppSettings::default()
            }
            .normalize()
            .corner_radius,
            Some(MIN_CORNER_RADIUS)
        );
        assert_eq!(
            AppSettings {
                corner_radius: Some(999.0),
                ..AppSettings::default()
            }
            .normalize()
            .corner_radius,
            Some(MAX_CORNER_RADIUS)
        );
        assert_eq!(
            AppSettings::default().normalize().corner_radius,
            Some(DEFAULT_CORNER_RADIUS)
        );
        // An older settings.json without the key also starts at 4 px, and a
        // `null` written by an intermediate build loads as the default too.
        let legacy: AppSettings = serde_json::from_str(r#"{"language":"zh"}"#).unwrap();
        assert_eq!(legacy.corner_radius, Some(DEFAULT_CORNER_RADIUS));
        let null_radius: AppSettings = serde_json::from_str(r#"{"corner_radius":null}"#).unwrap();
        assert_eq!(null_radius.corner_radius, Some(DEFAULT_CORNER_RADIUS));
        assert_eq!(clamped.sidebar_width, 200.0);
        assert_eq!(clamped.sidebar_workspaces_height, 96.0);
        assert_eq!(clamped.editor_width, 1200.0);
        assert_eq!(clamped.dock_width, 240.0);

        let clamped = AppSettings {
            sidebar_workspaces_height: 900.0,
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(clamped.sidebar_workspaces_height, 520.0);
    }

    #[test]
    fn language_defaults_to_chinese_but_keeps_an_explicit_english_choice() {
        let missing: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.language, Language::Zh);
        assert_eq!(missing.editor_mode, EditorMode::Drawer);
        assert!(missing.multi_host_window);

        let english: AppSettings = serde_json::from_str(r#"{"language":"en"}"#).unwrap();
        assert_eq!(english.language, Language::En);

        let single_host: AppSettings =
            serde_json::from_str(r#"{"multi_host_window":false}"#).unwrap();
        assert!(!single_host.multi_host_window);
    }

    #[test]
    fn editor_mode_round_trips_and_defaults_to_drawer() {
        let missing: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.editor_mode, EditorMode::Drawer);

        let classic: AppSettings = serde_json::from_str(r#"{"editor_mode":"classic"}"#).unwrap();
        assert_eq!(classic.editor_mode, EditorMode::Classic);
        let json = serde_json::to_string(&classic).unwrap();
        assert!(json.contains(r#""editor_mode":"classic""#));
    }

    #[test]
    fn navigation_arrows_round_trip_under_dotted_key() {
        let missing: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!missing.navigation_enabled, "arrows are hidden by default");

        let shown: AppSettings = serde_json::from_str(r#"{"navigation.enabled":true}"#).unwrap();
        assert!(shown.navigation_enabled);
        let json = serde_json::to_string(&shown).unwrap();
        assert!(json.contains(r#""navigation.enabled":true"#));
    }

    #[test]
    fn settings_with_old_shortcut_map_get_new_actions() {
        // A settings.json written before go_back/go_forward existed must still
        // gain them, without changing the chords the user already has.
        let mut shortcuts = default_shortcuts();
        shortcuts.remove("go_back");
        shortcuts.remove("go_forward");
        shortcuts.remove("settings");
        shortcuts.insert("save".to_string(), "Ctrl+Alt+S".to_string());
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
            Some(&"Ctrl+Alt+S".to_string())
        );
        assert_eq!(
            settings.shortcuts.get("settings"),
            Some(&"Ctrl+,".to_string())
        );
    }

    #[test]
    fn a_new_default_shortcut_never_steals_a_custom_chord() {
        let mut shortcuts = default_shortcuts();
        shortcuts.remove("new_window");
        // An older profile may already use the new default for something else.
        shortcuts.insert("save".to_string(), "Ctrl+Shift+N".to_string());
        let settings = AppSettings {
            shortcuts,
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(
            settings.shortcuts.get("save"),
            Some(&"Ctrl+Shift+N".to_string())
        );
        assert_eq!(
            settings.shortcuts.get("new_window"),
            Some(&String::new()),
            "a colliding default must add the action unbound"
        );
    }

    #[test]
    fn the_removed_ssh_shortcut_is_dropped_from_old_profiles() {
        let mut shortcuts = default_shortcuts();
        shortcuts.insert("connect_ssh".to_string(), "Ctrl+Alt+S".to_string());
        let settings = AppSettings {
            shortcuts,
            ..AppSettings::default()
        }
        .normalize();
        assert!(!settings.shortcuts.contains_key("connect_ssh"));
    }

    #[test]
    fn old_settings_get_layout_defaults() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"language":"zh","font_size":15.0}"#).unwrap();
        assert_eq!(settings.theme, ThemeId::default());
        assert_eq!(settings.sidebar_width, 248.0);
        assert_eq!(settings.sidebar_workspaces_height, 160.0);
        assert_eq!(settings.editor_width, 580.0);
        assert_eq!(settings.dock_width, 288.0);
        assert!(settings.remember_ssh_sessions);
        assert!(
            !settings.frosted_panes,
            "an old settings.json must keep terminal panes solid"
        );
        assert!(
            !settings.frosted_editor,
            "an old settings.json must keep the editor solid"
        );
        assert_eq!(
            settings.ssh_inactivity_timeout_secs, 0,
            "a settings.json written before the key existed must never time an SSH session out"
        );
        assert_eq!(
            settings.terminal_selection,
            TerminalSelectionAction::CopyAndKeep
        );
        assert_eq!(
            settings.terminal_right_click,
            TerminalRightClickAction::CopyOrPaste
        );
        assert_eq!(
            settings.terminal_middle_click,
            TerminalMiddleClickAction::None
        );
        let normalized = settings.normalize();
        assert!(!normalized.shortcuts.is_empty());
    }

    #[test]
    fn terminal_mouse_actions_round_trip() {
        let settings = AppSettings {
            terminal_selection: TerminalSelectionAction::CopyAndKeep,
            terminal_right_click: TerminalRightClickAction::ShowMenu,
            terminal_middle_click: TerminalMiddleClickAction::Paste,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(
            loaded.terminal_selection,
            TerminalSelectionAction::CopyAndKeep
        );
        assert_eq!(
            loaded.terminal_right_click,
            TerminalRightClickAction::ShowMenu
        );
        assert_eq!(
            loaded.terminal_middle_click,
            TerminalMiddleClickAction::Paste
        );
        assert!(json.contains("\"terminal_selection\":\"copy-and-keep\""));
        assert!(json.contains("\"terminal_right_click\":\"show-menu\""));
        assert!(json.contains("\"terminal_middle_click\":\"paste\""));
    }

    #[test]
    fn default_single_key_shortcuts_are_unique() {
        let mut seen = BTreeMap::new();
        for (action, chord) in default_shortcuts() {
            if chord.is_empty() || chord.contains(' ') {
                continue;
            }
            if let Some(previous) = seen.insert(chord.clone(), action.clone()) {
                panic!("{previous} and {action} both default to {chord}");
            }
        }
    }

    #[test]
    fn ssh_inactivity_timeout_round_trips() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"ssh_inactivity_timeout_secs":7200}"#).unwrap();
        assert_eq!(settings.ssh_inactivity_timeout_secs, 7200);

        let json = serde_json::to_string(&settings).unwrap();
        assert!(
            json.contains("\"ssh_inactivity_timeout_secs\":7200"),
            "the timeout must survive a save/load round trip: {json}"
        );

        // 0 is a meaningful value (never), not "missing".
        let settings: AppSettings =
            serde_json::from_str(r#"{"ssh_inactivity_timeout_secs":0}"#).unwrap();
        assert_eq!(settings.ssh_inactivity_timeout_secs, 0);
    }

    #[test]
    fn sidebar_workspaces_height_round_trips() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.sidebar_workspaces_height, 160.0);

        let settings = AppSettings {
            sidebar_workspaces_height: 232.0,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.sidebar_workspaces_height, 232.0);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"sidebar_workspaces_height":40}"#).unwrap();
        assert_eq!(loaded.sidebar_workspaces_height, 96.0);
    }

    #[test]
    fn window_blur_round_trips() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(settings.window_blur, "the default keeps the blur");

        let settings = AppSettings {
            window_blur: false,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert!(
            json.contains("\"window_blur\":false"),
            "the clear-glass choice must survive a save/load round trip: {json}"
        );
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert!(!loaded.window_blur);
    }

    #[test]
    fn frosted_panes_round_trips() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!settings.frosted_panes, "the default is solid panes");

        let settings = AppSettings {
            frosted_panes: true,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert!(
            json.contains("\"frosted_panes\":true"),
            "the pane material must survive a save/load round trip: {json}"
        );
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert!(loaded.frosted_panes);
    }

    #[test]
    fn frosted_editor_round_trips() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!settings.frosted_editor, "the default is a solid editor");

        let settings = AppSettings {
            frosted_editor: true,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert!(
            json.contains("\"frosted_editor\":true"),
            "the editor material must survive a save/load round trip: {json}"
        );
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert!(loaded.frosted_editor);
    }

    #[test]
    fn clear_acrylic_round_trips() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(
            settings.clear_acrylic,
            "the legacy acrylic stays the default: it keeps blurring an \
             inactive window, where the DWM system backdrop goes solid"
        );

        let settings = AppSettings {
            clear_acrylic: false,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert!(
            !loaded.clear_acrylic,
            "the system-backdrop choice must survive a save/load round trip: {json}"
        );
    }

    #[test]
    fn window_opacity_round_trips_and_normalizes() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            settings.window_opacity, None,
            "a fresh install follows the theme's [material] alpha"
        );

        let settings = AppSettings {
            window_opacity: Some(0.55),
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(
            loaded.window_opacity,
            Some(0.55),
            "the override must survive a save/load round trip: {json}"
        );

        let low: AppSettings = serde_json::from_str(r#"{"window_opacity":0.05}"#).unwrap();
        assert_eq!(low.window_opacity, Some(MIN_WINDOW_OPACITY));
        let high: AppSettings = serde_json::from_str(r#"{"window_opacity":1.5}"#).unwrap();
        assert_eq!(high.window_opacity, Some(1.0));
    }

    #[test]
    fn font_choices_round_trip_and_normalize() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"code_font":{"system":"  Consolas  "},"ui_font":"bundled"}"#)
                .unwrap();
        assert_eq!(
            settings.code_font,
            FontChoice::System("Consolas".to_string())
        );
        assert_eq!(settings.ui_font, FontChoice::Bundled);

        let json = serde_json::to_string(&settings).unwrap();
        let loaded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.code_font, settings.code_font);
        assert_eq!(loaded.ui_font, settings.ui_font);

        let empty = AppSettings {
            code_font: FontChoice::System("   ".to_string()),
            ui_font: FontChoice::System(String::new()),
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(empty.code_font, FontChoice::Auto);
        assert_eq!(empty.ui_font, FontChoice::Auto);
    }

    #[test]
    fn theme_roundtrip_and_unknown_key_is_preserved() {
        let settings: AppSettings = serde_json::from_str(r#"{"theme":"tokyo-night"}"#).unwrap();
        assert_eq!(settings.theme, ThemeId::parse("tokyo-night"));
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("tokyo-night"));

        // A theme written by a newer build must not invalidate every other
        // preference, and its key is kept so restoring the theme file takes
        // effect without rewriting settings.
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"some-future-theme","font_size":18.0}"#).unwrap();
        assert_eq!(settings.theme, ThemeId::parse("some-future-theme"));
        assert_eq!(settings.font_size, 18.0);
    }

    #[test]
    fn legacy_theme_key_still_loads() {
        let settings: AppSettings = serde_json::from_str(r#"{"theme":"hive"}"#).unwrap();
        assert_eq!(settings.theme, ThemeId::default());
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
            theme: ThemeId::parse("dracula"),
            font_size: 16.0,
            ui_font_size: 17.0,
            ..AppSettings::default()
        };
        settings
            .agents
            .push(AgentDefinition::new("mine", "Mine", "mine"));
        settings.set_disabled("codex", true);
        settings.save(&path).unwrap();
        let loaded = AppSettings::load_or_default(&path);
        assert_eq!(loaded.language, Language::Zh);
        assert_eq!(loaded.theme, ThemeId::parse("dracula"));
        assert_eq!(loaded.font_size, 16.0);
        assert_eq!(loaded.ui_font_size, 17.0);
        assert_eq!(loaded.agents.len(), 1);
        assert!(loaded.disabled("codex"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn option_group_defaults_match_vs_code() {
        let settings = AppSettings::default().normalize();
        assert_eq!(settings.explorer.sort_order, ExplorerSortOrder::Default);
        assert_eq!(settings.editor.auto_save, AutoSaveMode::AfterDelay);
        assert_eq!(settings.editor.auto_save_delay_ms, 350);
        assert!(settings.editor.hot_exit);
        assert_eq!(settings.search.max_results, 2000);
        assert_eq!(settings.search.context_lines, 0);
        assert_eq!(settings.scm.untracked_changes, UntrackedChanges::Mixed);
        assert!(settings.scm.open_diff_on_click);
        assert!(!settings.scm.enable_smart_commit);
        assert_eq!(settings.scm.input_validation_length, 72);
        assert_eq!(settings.scm.input_validation_subject_length, 50);
        assert!(settings.scm.discard_untracked_to_trash);
    }

    #[test]
    fn old_settings_gain_option_groups() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"language":"zh","font_size":15.0}"#).unwrap();
        assert_eq!(settings.ui_font_size, DEFAULT_UI_FONT_SIZE);
        assert_eq!(settings.editor.auto_save_delay_ms, 350);
        assert_eq!(settings.scm.untracked_changes, UntrackedChanges::Mixed);
        assert!(settings.search.include.is_empty());
        assert!(!settings.explorer.compact_folders);
    }

    #[test]
    fn file_nesting_defaults_are_off_but_configured() {
        let settings = AppSettings::default();
        assert!(!settings.explorer.file_nesting);
        assert!(settings.explorer.file_nesting_expand);
        assert!(settings.explorer.badges.is_empty());
        let parents: Vec<&str> = settings
            .explorer
            .file_nesting_patterns
            .iter()
            .map(|pattern| pattern.parent.as_str())
            .collect();
        assert!(parents.contains(&"*.ts"));
        assert!(parents.contains(&"package.json"));

        // An `explorer` object written before nesting existed still gains the
        // built-in rules instead of silently ending up empty. The old
        // `confirm_delete` key is ignored now that the choice is fixed.
        let old: AppSettings =
            serde_json::from_str(r#"{"explorer":{"confirm_delete":false}}"#).unwrap();
        assert!(
            old.explorer
                .file_nesting_patterns
                .iter()
                .any(|pattern| pattern.parent == "*.ts")
        );
    }

    #[test]
    fn file_nesting_and_badges_roundtrip_and_normalize() {
        let mut settings = AppSettings::default();
        settings.explorer.file_nesting = true;
        settings.explorer.file_nesting_patterns = vec![FileNestingPattern {
            parent: " *.ts ".to_string(),
            children: " ${capture}.js ".to_string(),
        }];
        settings.explorer.badges = vec![ExplorerBadgeRule {
            pattern: " *.lock ".to_string(),
            label: " L ".to_string(),
            color: Some(" #ff8800 ".to_string()),
        }];

        let json = serde_json::to_string(&settings).unwrap();
        let loaded = serde_json::from_str::<AppSettings>(&json)
            .unwrap()
            .normalize();
        assert!(loaded.explorer.file_nesting);
        assert_eq!(
            loaded.explorer.file_nesting_patterns,
            vec![FileNestingPattern {
                parent: "*.ts".to_string(),
                children: "${capture}.js".to_string(),
            }]
        );
        assert_eq!(
            loaded.explorer.badges,
            vec![ExplorerBadgeRule {
                pattern: "*.lock".to_string(),
                label: "L".to_string(),
                color: Some("#ff8800".to_string()),
            }]
        );
    }

    #[test]
    fn empty_nesting_and_badge_entries_are_dropped() {
        let settings = AppSettings {
            explorer: ExplorerSettings {
                file_nesting_patterns: vec![
                    FileNestingPattern {
                        parent: " ".to_string(),
                        children: "*.js".to_string(),
                    },
                    FileNestingPattern {
                        parent: "*.ts".to_string(),
                        children: " ".to_string(),
                    },
                    FileNestingPattern {
                        parent: "*.ts".to_string(),
                        children: "${capture}.js".to_string(),
                    },
                    FileNestingPattern {
                        parent: " *.ts ".to_string(),
                        children: "${capture}.js".to_string(),
                    },
                ],
                badges: vec![
                    ExplorerBadgeRule {
                        pattern: " ".to_string(),
                        label: "X".to_string(),
                        color: None,
                    },
                    ExplorerBadgeRule {
                        pattern: "*.lock".to_string(),
                        label: " ".to_string(),
                        color: None,
                    },
                    ExplorerBadgeRule {
                        pattern: "*.lock".to_string(),
                        label: "L".to_string(),
                        color: Some(" ".to_string()),
                    },
                ],
                ..ExplorerSettings::default()
            },
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(settings.explorer.file_nesting_patterns.len(), 1);
        assert_eq!(settings.explorer.badges.len(), 1);
        assert_eq!(settings.explorer.badges[0].color, None);
    }

    #[test]
    fn option_groups_roundtrip_and_normalize() {
        let mut settings = AppSettings::default();
        settings.explorer.sort_order = ExplorerSortOrder::Modified;
        settings.editor.auto_save = AutoSaveMode::Off;
        settings.search.include = vec![" src/** ".to_string(), String::new(), "src/**".to_string()];
        settings.search.exclude = vec!["*.lock".to_string()];
        settings.scm.untracked_changes = UntrackedChanges::Separate;
        settings.scm.enable_smart_commit = true;
        settings.scm.smart_commit_changes = SmartCommitChanges::Tracked;
        settings.scm.post_commit_command = PostCommitCommand::Push;

        let json = serde_json::to_string(&settings).unwrap();
        let loaded = serde_json::from_str::<AppSettings>(&json)
            .unwrap()
            .normalize();
        assert_eq!(loaded.explorer.sort_order, ExplorerSortOrder::Modified);
        assert_eq!(loaded.editor.auto_save, AutoSaveMode::Off);
        assert_eq!(loaded.search.include, vec!["src/**".to_string()]);
        assert_eq!(loaded.search.exclude, vec!["*.lock".to_string()]);
        assert_eq!(loaded.scm.untracked_changes, UntrackedChanges::Separate);
        assert_eq!(loaded.scm.smart_commit_changes, SmartCommitChanges::Tracked);
        assert_eq!(loaded.scm.post_commit_command, PostCommitCommand::Push);
    }

    #[test]
    fn invalid_option_values_are_clamped() {
        let settings = AppSettings {
            editor: EditorSettings {
                auto_save_delay_ms: 0,
                ..EditorSettings::default()
            },
            search: SearchSettings {
                context_lines: 999,
                max_results: 9_999_999,
                ..SearchSettings::default()
            },
            scm: ScmSettings {
                input_validation_length: 1,
                input_validation_subject_length: 900,
                commit_history_limit: 0,
                ..ScmSettings::default()
            },
            ..AppSettings::default()
        }
        .normalize();
        assert_eq!(settings.editor.auto_save_delay_ms, 50);
        assert_eq!(settings.search.context_lines, 20);
        assert_eq!(settings.search.max_results, 200_000);
        assert_eq!(settings.scm.input_validation_length, 10);
        assert_eq!(settings.scm.input_validation_subject_length, 10);
        assert_eq!(settings.scm.commit_history_limit, 1);
    }

    #[test]
    fn a_settings_save_keeps_another_windows_changes() {
        let baseline = AppSettings::default();
        let mut local = baseline.clone();
        local.theme = ThemeId::parse("dracula");
        let mut disk = baseline.clone();
        disk.font_size = 18.0;
        disk.language = Language::Zh;

        local.merge_foreign_changes(&disk, &baseline);

        // The local change wins; untouched fields take what the other window
        // wrote instead of being reset to this window's stale snapshot.
        assert_eq!(local.theme, ThemeId::parse("dracula"));
        assert_eq!(local.font_size, 18.0);
        assert_eq!(local.language, Language::Zh);
    }

    #[test]
    fn corrupt_settings_are_backed_up() {
        let dir = std::env::temp_dir().join(format!("cob-config-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, "{oops").unwrap();
        assert!(AppSettings::load_for_merge(&path).is_none());
        assert_eq!(fs::read(&path).unwrap(), b"{oops");
        let loaded = AppSettings::load_or_default(&path);
        assert_eq!(loaded.font_size, 14.0);
        fs::write(&path, [0xff, 0x00]).unwrap();
        AppSettings::load_or_default(&path);
        assert!(!path.exists());
        let backups = dir
            .read_dir()
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry.file_name().to_string_lossy().starts_with("settings.json.broken-")
            })
            .map(|entry| fs::read(entry.path()).unwrap())
            .collect::<Vec<_>>();
        assert!(backups.iter().any(|bytes| bytes == b"{oops"));
        assert!(backups.iter().any(|bytes| bytes == &[0xff, 0x00]));
        let _ = fs::remove_dir_all(dir);
    }
}
