//! User settings: language, theme, editor/terminal font size, disabled agents,
//! custom agent definitions, shortcut overrides and the Explorer/Editor/Search/
//! SCM option groups that mirror VS Code's defaults.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cob_agent::{AgentDefinition, normalize_list};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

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
///
/// Serialization goes through [`Theme::key`] instead of a serde rename so the
/// default theme follows the product slug: a brand rename must not leave an
/// old name hard-coded in `settings.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// The built-in palette; its key is the product slug.
    #[default]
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
        // default palette; keep loading them as the same theme. `"hive"` was
        // written by an early build that used the short name, before the slug
        // settled on `"hive-deck"`.
        if key == cob_brand::LEGACY_SLUG || key == "hive" {
            return Some(Self::CobDeck);
        }
        Self::ALL.into_iter().find(|theme| theme.key() == key)
    }
}

impl Serialize for Theme {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for Theme {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::from_key(&key).ok_or_else(|| D::Error::unknown_variant(&key, &[]))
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
    /// Ask before deleting an entry.
    pub confirm_delete: bool,
    /// Allow dragging rows inside the tree.
    pub enable_drag_and_drop: bool,
    /// Collapse single-child directory chains into one row.
    pub compact_folders: bool,
    pub sort_order: ExplorerSortOrder,
    /// Reveal the active editor in the tree.
    pub auto_reveal: bool,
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
            confirm_delete: true,
            enable_drag_and_drop: true,
            compact_folders: false,
            sort_order: ExplorerSortOrder::Default,
            auto_reveal: true,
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
    /// Open a file with a single click as a preview tab (italic, replaced by
    /// the next preview). Double-click pins it.
    pub preview_tabs: bool,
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
            preview_tabs: false,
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
    pub use_gitignore: bool,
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
            use_gitignore: true,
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
    #[serde(default, deserialize_with = "deserialize_theme")]
    pub theme: Theme,
    #[serde(default, deserialize_with = "deserialize_shell_prompt")]
    pub shell_prompt: ShellPrompt,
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
    /// One-time migration: the first run after the default window was made
    /// larger ignores the size saved by the previous build, so that change is
    /// visible without deleting `settings.json`.
    #[serde(default)]
    pub window_size_seeded: bool,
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
    #[serde(default, deserialize_with = "deserialize_theme")]
    theme: Theme,
    #[serde(default, deserialize_with = "deserialize_shell_prompt")]
    shell_prompt: ShellPrompt,
    #[serde(default = "default_font_size")]
    font_size: f32,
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
    #[serde(default = "default_sidebar_width")]
    sidebar_width: f32,
    #[serde(default = "default_editor_width")]
    editor_width: f32,
    #[serde(default = "default_dock_width")]
    dock_width: f32,
    #[serde(default = "default_remember_ssh")]
    remember_ssh_sessions: bool,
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
            shell_prompt: raw.shell_prompt,
            font_size: raw.font_size,
            disabled_agents: raw.disabled_agents,
            agents: raw.agents,
            shortcuts: raw.shortcuts,
            window_width: raw.window_width,
            window_height: raw.window_height,
            window_size_seeded: raw.window_size_seeded,
            sidebar_width: raw.sidebar_width,
            editor_width: raw.editor_width,
            dock_width: raw.dock_width,
            remember_ssh_sessions: raw.remember_ssh_sessions,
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
            agents: Vec::new(),
            shortcuts: default_shortcuts(),
            window_width: None,
            window_height: None,
            window_size_seeded: false,
            sidebar_width: default_sidebar_width(),
            editor_width: default_editor_width(),
            dock_width: default_dock_width(),
            remember_ssh_sessions: default_remember_ssh(),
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
        self.window_width = self.window_width.map(|width| width.clamp(760.0, 3840.0));
        self.window_height = self.window_height.map(|height| height.clamp(480.0, 2160.0));
        self.sidebar_width = self.sidebar_width.clamp(200.0, 360.0);
        self.editor_width = self.editor_width.clamp(320.0, 1200.0);
        self.dock_width = self.dock_width.clamp(240.0, 560.0);
        self.agents = normalize_list(std::mem::take(&mut self.agents));
        self.disabled_agents.sort();
        self.disabled_agents.dedup();
        if self.shortcuts.is_empty() {
            self.shortcuts = default_shortcuts();
        } else {
            // Actions added in later versions get their default chord without
            // touching chords the user has customised.
            for (action, chord) in default_shortcuts() {
                self.shortcuts.entry(action).or_insert(chord);
            }
        }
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
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(settings) => settings,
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
        let text = fs::read_to_string(path).ok()?;
        serde_json::from_str::<Self>(&text).ok()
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

pub fn default_shortcuts() -> BTreeMap<String, String> {
    [
        // Not Ctrl+K: a focused terminal owns bare Ctrl+letter chords for
        // readline, so the palette could not be opened from a shell.
        ("palette", "Ctrl+Shift+P"),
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
        ("new_window", "Ctrl+Shift+N"),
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
    fn option_group_defaults_match_vs_code() {
        let settings = AppSettings::default().normalize();
        assert_eq!(settings.explorer.sort_order, ExplorerSortOrder::Default);
        assert!(settings.explorer.confirm_delete);
        assert!(settings.explorer.auto_reveal);
        assert_eq!(settings.editor.auto_save, AutoSaveMode::AfterDelay);
        assert_eq!(settings.editor.auto_save_delay_ms, 350);
        assert!(settings.editor.hot_exit);
        assert!(settings.search.use_gitignore);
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
        assert_eq!(settings.editor.auto_save_delay_ms, 350);
        assert_eq!(settings.scm.untracked_changes, UntrackedChanges::Mixed);
        assert!(settings.search.include.is_empty());
        assert!(settings.explorer.confirm_delete);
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
        // built-in rules instead of silently ending up empty.
        let old: AppSettings =
            serde_json::from_str(r#"{"explorer":{"confirm_delete":false}}"#).unwrap();
        assert!(!old.explorer.confirm_delete);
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
        local.theme = Theme::Nord;
        let mut disk = baseline.clone();
        disk.font_size = 18.0;
        disk.language = Language::Zh;

        local.merge_foreign_changes(&disk, &baseline);

        // The local change wins; untouched fields take what the other window
        // wrote instead of being reset to this window's stale snapshot.
        assert_eq!(local.theme, Theme::Nord);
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
