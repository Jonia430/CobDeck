//! Data-driven themes: TOML documents, validation, inheritance and resolution.
//!
//! A theme file only describes colours. Resolution turns it into a
//! [`ThemeData`] with a complete [`UiPalette`], reusing the same derivation as
//! the built-in catalogue so a hand-written theme and a built-in one follow
//! identical rules.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{PaletteInputs, Scheme, Theme, UiPalette, derive_palette, mix};
use cob_term::Rgb;

/// Only schema version 1 exists.
pub const SCHEMA: u32 = 1;

/// Prefix that distinguishes a user theme id from a built-in key.
pub const USER_PREFIX: &str = "file:";

/// The durable identity of a theme.
///
/// Built-in themes use their stable key (`"cobdeck"`, `"tokyo-night"`); user
/// themes use `"file:<stem>"` so a user file can never shadow a built-in one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThemeId(String);

impl ThemeId {
    pub fn builtin(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    pub fn user(stem: impl Into<String>) -> Self {
        Self(format!("{USER_PREFIX}{}", stem.into()))
    }

    pub fn parse(raw: &str) -> Self {
        Self(raw.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_user(&self) -> bool {
        self.0.starts_with(USER_PREFIX)
    }

    /// The file stem for a user theme.
    pub fn stem(&self) -> Option<&str> {
        self.0.strip_prefix(USER_PREFIX)
    }
}

impl fmt::Display for ThemeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<Theme> for ThemeId {
    fn from(theme: Theme) -> Self {
        Self::builtin(theme.key())
    }
}

impl Default for ThemeId {
    fn default() -> Self {
        Self::builtin(cob_brand::SLUG)
    }
}

impl Serialize for ThemeId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ThemeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        // Settings written before the rename used the old product slug (or the
        // short early name) for the default palette.
        if raw == cob_brand::LEGACY_SLUG || raw == "hive" {
            return Ok(Self::default());
        }
        // Nord, Gruvbox and Solarized were removed from the built-in
        // catalogue on 2026-11-08. A settings file that still names one moves
        // to the default instead of pinning a key that can never resolve.
        if matches!(
            raw.as_str(),
            "nord" | "gruvbox-dark" | "gruvbox-light" | "solarized-dark" | "solarized-light"
        ) {
            return Ok(Self::default());
        }
        // An unknown key is preserved: the user may restore the theme file
        // later, and the loader falls back to the default until then.
        Ok(Self::parse(&raw))
    }
}

/// Display metrics a theme may tune. Kept separate from colours because layout
/// code reads them during hit testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiMetrics {
    pub radius_sm: f32,
    pub radius_md: f32,
    pub border_width: f32,
    pub terminal_padding: f32,
    pub scrollbar_width: f32,
}

impl Default for UiMetrics {
    fn default() -> Self {
        Self {
            radius_sm: 5.0,
            radius_md: 8.0,
            border_width: 1.0,
            terminal_padding: 6.0,
            scrollbar_width: 8.0,
        }
    }
}

/// The easing curve a theme asks for. The render layer maps these to its own
/// animation library; `cob-theme` only carries the name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionEasing {
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    /// A fast-out curve with a spring-like settle. GPUI 0.2.2 requires an
    /// easing output in `0..=1`, so this cannot overshoot.
    Spring,
}

impl MotionEasing {
    /// The value used in `[motion] easing = "..."`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::EaseIn => "ease-in",
            Self::EaseOut => "ease-out",
            Self::EaseInOut => "ease-in-out",
            Self::Spring => "spring",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [
            Self::Linear,
            Self::EaseIn,
            Self::EaseOut,
            Self::EaseInOut,
            Self::Spring,
        ]
        .into_iter()
        .find(|easing| easing.key() == key)
    }
}

/// Motion policy: whether small UI transitions run and how long they last.
///
/// This is display data like colour and metrics: the operating system's
/// reduced-motion setting and the frame-budget gate can still turn it off, but
/// they never change anything a theme cannot express.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionSpec {
    pub enabled: bool,
    pub duration_ms: u32,
    pub easing: MotionEasing,
}

impl Default for MotionSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            duration_ms: 140,
            easing: MotionEasing::EaseOut,
        }
    }
}

/// Longest motion a theme may request. Anything above is a mistake, not a
/// preference, and is rejected with a readable error.
pub const MOTION_MAX_MS: u32 = 2000;

/// The token classes a theme can colour. The render layer's scanner labels a
/// piece of code with one of these and looks the colour up in
/// [`SyntaxColors`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyntaxToken {
    Keyword,
    String,
    Comment,
    Number,
    Function,
    Type,
    Constant,
    Invalid,
}

/// Syntax colours are reserved for Markdown code blocks and diff text; the
/// editor itself has no syntax highlighting yet.
///
/// Every field is resolved: a theme that omits `[syntax]` still gets a usable
/// set derived from its accent and ANSI palette, so a token is never "no
/// colour".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SyntaxColors {
    pub keyword: u32,
    pub string: u32,
    pub comment: u32,
    pub number: u32,
    pub function: u32,
    pub ty: u32,
    pub constant: u32,
    pub invalid: u32,
}

impl SyntaxColors {
    pub fn get(&self, token: SyntaxToken) -> u32 {
        match token {
            SyntaxToken::Keyword => self.keyword,
            SyntaxToken::String => self.string,
            SyntaxToken::Comment => self.comment,
            SyntaxToken::Number => self.number,
            SyntaxToken::Function => self.function,
            SyntaxToken::Type => self.ty,
            SyntaxToken::Constant => self.constant,
            SyntaxToken::Invalid => self.invalid,
        }
    }
}

/// A fully resolved theme: every colour and metric a renderer needs.
///
/// `PartialEq` lets the render layer keep the current snapshot when the same
/// theme is applied again (a settings page opening, a reload with unchanged
/// files), so applying an unchanged theme does not bump the revision and
/// invalidate caches.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeData {
    pub id: ThemeId,
    pub name: String,
    pub scheme: Scheme,
    pub author: Option<String>,
    pub font_family: Option<String>,
    pub palette: UiPalette,
    pub metrics: UiMetrics,
    pub motion: MotionSpec,
    pub syntax: SyntaxColors,
    /// A theme that wants a translucent window declares it here; `None` keeps
    /// the solid window. The app can still force it off in Settings.
    pub material: Option<Material>,
}

/// Window material: how much of the chrome is tinted over the system backdrop
/// (Windows Acrylic, macOS vibrancy) instead of a solid plane.
///
/// The chrome uses this directly. A terminal pane can follow it through the
/// app's Frosted panes setting, but never below [`Material::MIN_PANE_ALPHA`];
/// the editor always keeps its opaque background.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    /// Opacity of the chrome planes (titlebar, sidebar, dock, rail, status bar).
    pub window_alpha: f32,
}

impl Material {
    /// Used when `[material]` exists but omits the field.
    pub const DEFAULT_WINDOW_ALPHA: f32 = 0.78;
    /// The schema floor; below this the chrome stops being readable over a
    /// bright wallpaper.
    pub const MIN_WINDOW_ALPHA: f32 = 0.2;
    /// A pane surface carries terminal text directly, so it needs more body
    /// than the chrome even when the theme asks for a very transparent window.
    pub const MIN_PANE_ALPHA: f32 = 0.86;
}

impl ThemeData {
    pub fn palette(&self) -> &UiPalette {
        &self.palette
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeError {
    pub path: String,
    pub message: String,
}

impl fmt::Display for ThemeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path, self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeWarning {
    pub path: String,
    pub message: String,
}

impl fmt::Display for ThemeWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path, self.message)
    }
}

/// The result of loading one directory or the built-in catalogue. A bad file
/// never prevents the others from loading.
#[derive(Clone, Debug, Default)]
pub struct LoadedThemes {
    pub themes: Vec<ThemeData>,
    pub errors: Vec<ThemeError>,
    pub warnings: Vec<ThemeWarning>,
}

impl LoadedThemes {
    pub fn get(&self, id: &ThemeId) -> Option<&ThemeData> {
        self.themes.iter().find(|theme| &theme.id == id)
    }
}

// -- raw document ----------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct ThemeDoc {
    schema: Option<u32>,
    meta: Meta,
    foundation: Foundation,
    semantic: Semantic,
    components: Components,
    terminal: TerminalDoc,
    metrics: MetricsDoc,
    motion: MotionDoc,
    syntax: SyntaxDoc,
    material: Option<MaterialDoc>,
}

/// `[material]`: opt into a translucent window. A section without fields uses
/// the default opacity.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct MaterialDoc {
    window_alpha: Option<f32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Meta {
    key: Option<String>,
    name: Option<String>,
    scheme: Option<String>,
    author: Option<String>,
    extends: Option<String>,
    font_family: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Foundation {
    bg: Option<String>,
    panel: Option<String>,
    panel_alt: Option<String>,
    surface: Option<String>,
    border: Option<String>,
    text: Option<String>,
    muted: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Semantic {
    accent: Option<String>,
    danger: Option<String>,
    warn: Option<String>,
    info: Option<String>,
    success: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Components {
    bg: Option<String>,
    panel: Option<String>,
    panel_alt: Option<String>,
    editor_bg: Option<String>,
    input_bg: Option<String>,
    hover: Option<String>,
    hover_strong: Option<String>,
    selected: Option<String>,
    selection_bg: Option<String>,
    tab_active_bg: Option<String>,
    tab_inactive_bg: Option<String>,
    border: Option<String>,
    border_soft: Option<String>,
    border_strong: Option<String>,
    separator: Option<String>,
    text: Option<String>,
    text_secondary: Option<String>,
    muted: Option<String>,
    faint: Option<String>,
    dim: Option<String>,
    disabled: Option<String>,
    accent: Option<String>,
    accent_hover: Option<String>,
    accent_bg: Option<String>,
    accent_bg_dim: Option<String>,
    accent_border: Option<String>,
    accent_border_strong: Option<String>,
    danger: Option<String>,
    danger_text: Option<String>,
    danger_bg: Option<String>,
    danger_border: Option<String>,
    warn: Option<String>,
    warn_bg: Option<String>,
    success_text: Option<String>,
    diff_added_bg: Option<String>,
    diff_removed_bg: Option<String>,
    diff_added_highlight_bg: Option<String>,
    diff_removed_highlight_bg: Option<String>,
    info: Option<String>,
    overlay: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct TerminalDoc {
    ansi: Option<Vec<String>>,
    cursor: Option<String>,
    background: Option<String>,
    foreground: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct MetricsDoc {
    radius_sm: Option<f32>,
    radius_md: Option<f32>,
    border_width: Option<f32>,
    terminal_padding: Option<f32>,
    scrollbar_width: Option<f32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct MotionDoc {
    enabled: Option<bool>,
    duration_ms: Option<u32>,
    easing: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct SyntaxDoc {
    keyword: Option<String>,
    string: Option<String>,
    comment: Option<String>,
    number: Option<String>,
    function: Option<String>,
    #[serde(rename = "type")]
    ty: Option<String>,
    constant: Option<String>,
    invalid: Option<String>,
}

// -- known keys ------------------------------------------------------------

const TOP_KEYS: &[&str] = &[
    "schema",
    "meta",
    "foundation",
    "semantic",
    "components",
    "terminal",
    "metrics",
    "motion",
    "syntax",
    "material",
];

const META_KEYS: &[&str] = &["key", "name", "scheme", "author", "extends", "font_family"];
const FOUNDATION_KEYS: &[&str] = &[
    "bg",
    "panel",
    "panel_alt",
    "surface",
    "border",
    "text",
    "muted",
];
const SEMANTIC_KEYS: &[&str] = &["accent", "danger", "warn", "info", "success"];
const COMPONENT_KEYS: &[&str] = &[
    "bg",
    "panel",
    "panel_alt",
    "editor_bg",
    "input_bg",
    "hover",
    "hover_strong",
    "selected",
    "selection_bg",
    "tab_active_bg",
    "tab_inactive_bg",
    "border",
    "border_soft",
    "border_strong",
    "separator",
    "text",
    "text_secondary",
    "muted",
    "faint",
    "dim",
    "disabled",
    "accent",
    "accent_hover",
    "accent_bg",
    "accent_bg_dim",
    "accent_border",
    "accent_border_strong",
    "danger",
    "danger_text",
    "danger_bg",
    "danger_border",
    "warn",
    "warn_bg",
    "success_text",
    "diff_added_bg",
    "diff_removed_bg",
    "diff_added_highlight_bg",
    "diff_removed_highlight_bg",
    "info",
    "overlay",
];
const TERMINAL_KEYS: &[&str] = &["ansi", "cursor", "background", "foreground"];
const METRICS_KEYS: &[&str] = &[
    "radius_sm",
    "radius_md",
    "border_width",
    "terminal_padding",
    "scrollbar_width",
];
const MOTION_KEYS: &[&str] = &["enabled", "duration_ms", "easing"];
const SYNTAX_KEYS: &[&str] = &[
    "keyword", "string", "comment", "number", "function", "type", "constant", "invalid",
];
const MATERIAL_KEYS: &[&str] = &["window_alpha"];

// -- built-ins -------------------------------------------------------------

/// Built-in themes, compiled into the binary as data.
const BUILTIN_SOURCES: &[(&str, &str)] = &[
    ("cobdeck", include_str!("../themes/cobdeck.toml")),
    (
        "catppuccin-mocha",
        include_str!("../themes/catppuccin-mocha.toml"),
    ),
    ("tokyo-night", include_str!("../themes/tokyo-night.toml")),
    ("dracula", include_str!("../themes/dracula.toml")),
    ("rose-pine", include_str!("../themes/rose-pine.toml")),
    ("kanagawa", include_str!("../themes/kanagawa.toml")),
    ("vesper", include_str!("../themes/vesper.toml")),
    (
        "catppuccin-latte",
        include_str!("../themes/catppuccin-latte.toml"),
    ),
    ("one-light", include_str!("../themes/one-light.toml")),
    // Data-only built-ins: no `Theme` variant and no Rust palette to keep in
    // sync — the TOML is the whole theme.
    ("proof", include_str!("../themes/proof.toml")),
    ("ink", include_str!("../themes/ink.toml")),
    ("dusk", include_str!("../themes/dusk.toml")),
];

/// Load the compiled-in catalogue. A broken built-in is a build/test failure,
/// but it is reported as an error rather than panicking at runtime.
pub fn builtins() -> LoadedThemes {
    let mut loaded = LoadedThemes::default();
    for (key, source) in BUILTIN_SOURCES {
        let path = format!("builtin:{key}");
        match parse_and_resolve(&ThemeId::builtin(*key), source, &path) {
            Ok((theme, warnings)) => {
                loaded.themes.push(theme);
                loaded.warnings.extend(warnings);
            }
            Err(error) => loaded.errors.push(error),
        }
    }
    loaded
}

/// Load user themes from `dir`, resolving `extends` against both the built-in
/// catalogue and other files in the same directory.
///
/// Non-`.toml` and hidden files are skipped. One bad file does not affect the
/// others.
pub fn load_dir(dir: &Path) -> LoadedThemes {
    let mut loaded = LoadedThemes::default();

    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return loaded,
        Err(error) => {
            loaded.errors.push(ThemeError {
                path: dir.display().to_string(),
                message: format!("cannot read theme directory: {error}"),
            });
            return loaded;
        }
    };

    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("toml")
                && !path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|stem| stem.starts_with('.'))
        })
        .collect();
    files.sort();

    // Parse every file to a TOML value first so `extends` can refer to a file
    // that comes later in the directory order.
    let mut values: BTreeMap<ThemeId, toml::Value> = BTreeMap::new();
    let mut paths: BTreeMap<ThemeId, String> = BTreeMap::new();
    for file in files {
        let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let id = ThemeId::user(stem);
        let path = file.display().to_string();
        let source = match std::fs::read_to_string(&file) {
            Ok(source) => source,
            Err(error) => {
                loaded.errors.push(ThemeError {
                    path,
                    message: format!("cannot read file: {error}"),
                });
                continue;
            }
        };
        match toml::from_str::<toml::Value>(&source) {
            Ok(value) => {
                values.insert(id.clone(), value);
                paths.insert(id, path);
            }
            Err(error) => loaded.errors.push(ThemeError {
                path,
                message: error.to_string(),
            }),
        }
    }

    let builtin_values = builtin_values();
    let mut resolved: BTreeMap<ThemeId, ThemeData> = BTreeMap::new();
    let ids: Vec<ThemeId> = values.keys().cloned().collect();
    for id in ids {
        let mut stack = Vec::new();
        match resolve_with_extends(
            &id,
            &values,
            &paths,
            &builtin_values,
            &mut stack,
            &mut loaded,
        ) {
            Some(theme) => {
                resolved.insert(id, theme);
            }
            None => continue,
        }
    }

    // Resolve parents before children so an extended palette is available.
    // `resolve_with_extends` already resolves the merged value directly, so
    // insertion order does not matter; sort for stable output.
    loaded.themes = resolved.into_values().collect();
    loaded
}

/// Built-in themes plus user themes.
pub fn load_all(dir: &Path) -> LoadedThemes {
    let mut loaded = builtins();
    let user = load_dir(dir);
    loaded.themes.extend(user.themes);
    loaded.errors.extend(user.errors);
    loaded.warnings.extend(user.warnings);
    loaded
}

fn builtin_values() -> BTreeMap<ThemeId, toml::Value> {
    let mut values = BTreeMap::new();
    for (key, source) in BUILTIN_SOURCES {
        if let Ok(value) = toml::from_str::<toml::Value>(source) {
            values.insert(ThemeId::builtin(*key), value);
        }
    }
    values
}

fn resolve_with_extends(
    id: &ThemeId,
    values: &BTreeMap<ThemeId, toml::Value>,
    paths: &BTreeMap<ThemeId, String>,
    builtin_values: &BTreeMap<ThemeId, toml::Value>,
    stack: &mut Vec<ThemeId>,
    loaded: &mut LoadedThemes,
) -> Option<ThemeData> {
    let path = paths.get(id).cloned().unwrap_or_else(|| id.to_string());
    let value = values.get(id)?;

    // Warn about keys in the file the user actually wrote, not the merged
    // document.
    warn_unknown_keys(value, &path, &mut loaded.warnings);

    let merged = merged_value(id, values, builtin_values, stack, &mut loaded.errors, &path)?;

    match doc_from_value(&merged).and_then(|doc| resolve_doc(id, &doc)) {
        Ok(theme) => Some(theme),
        Err(message) => {
            loaded.errors.push(ThemeError { path, message });
            None
        }
    }
}

fn merged_value(
    id: &ThemeId,
    values: &BTreeMap<ThemeId, toml::Value>,
    builtin_values: &BTreeMap<ThemeId, toml::Value>,
    stack: &mut Vec<ThemeId>,
    errors: &mut Vec<ThemeError>,
    path: &str,
) -> Option<toml::Value> {
    if stack.contains(id) {
        let chain: Vec<String> = stack.iter().map(|id| id.to_string()).collect();
        errors.push(ThemeError {
            path: path.to_string(),
            message: format!("extends cycle: {} -> {id}", chain.join(" -> ")),
        });
        return None;
    }
    let value = values.get(id).or_else(|| builtin_values.get(id))?.clone();
    stack.push(id.clone());

    let mut merged = match meta_extends(&value) {
        Some(parent) => match extends_id(&parent, values, builtin_values) {
            Some(parent_id) => {
                match merged_value(&parent_id, values, builtin_values, stack, errors, path) {
                    Some(parent_value) => parent_value,
                    None => {
                        stack.pop();
                        return None;
                    }
                }
            }
            None => {
                errors.push(ThemeError {
                    path: path.to_string(),
                    message: format!("extends target '{parent}' was not found"),
                });
                stack.pop();
                return None;
            }
        },
        None => value.clone(),
    };
    deep_merge(&mut merged, &value);
    stack.pop();
    Some(merged)
}

fn extends_id(
    raw: &str,
    values: &BTreeMap<ThemeId, toml::Value>,
    builtin_values: &BTreeMap<ThemeId, toml::Value>,
) -> Option<ThemeId> {
    if raw.starts_with(USER_PREFIX) {
        let id = ThemeId::parse(raw);
        return (values.contains_key(&id) || builtin_values.contains_key(&id)).then_some(id);
    }
    let builtin = ThemeId::builtin(raw);
    if builtin_values.contains_key(&builtin) {
        return Some(builtin);
    }
    let user = ThemeId::user(raw);
    values.contains_key(&user).then_some(user)
}

fn meta_extends(value: &toml::Value) -> Option<String> {
    value
        .get("meta")
        .and_then(|meta| meta.get("extends"))
        .and_then(|extends| extends.as_str())
        .map(str::to_string)
}

fn deep_merge(base: &mut toml::Value, overlay: &toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(key) {
                    Some(existing) => deep_merge(existing, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (base, overlay) => *base = overlay.clone(),
    }
}

fn warn_unknown_keys(value: &toml::Value, path: &str, warnings: &mut Vec<ThemeWarning>) {
    let Some(table) = value.as_table() else {
        return;
    };
    for key in table.keys() {
        if !TOP_KEYS.contains(&key.as_str()) {
            warnings.push(ThemeWarning {
                path: path.to_string(),
                message: format!("unknown section '{key}'"),
            });
        }
    }
    warn_section(table, "meta", META_KEYS, path, warnings);
    warn_section(table, "foundation", FOUNDATION_KEYS, path, warnings);
    warn_section(table, "semantic", SEMANTIC_KEYS, path, warnings);
    warn_section(table, "components", COMPONENT_KEYS, path, warnings);
    warn_section(table, "terminal", TERMINAL_KEYS, path, warnings);
    warn_section(table, "metrics", METRICS_KEYS, path, warnings);
    warn_section(table, "motion", MOTION_KEYS, path, warnings);
    warn_section(table, "syntax", SYNTAX_KEYS, path, warnings);
    warn_section(table, "material", MATERIAL_KEYS, path, warnings);
}

fn warn_section(
    table: &toml::Table,
    section: &str,
    allowed: &[&str],
    path: &str,
    warnings: &mut Vec<ThemeWarning>,
) {
    let Some(values) = table.get(section).and_then(|value| value.as_table()) else {
        return;
    };
    for key in values.keys() {
        if !allowed.contains(&key.as_str()) {
            warnings.push(ThemeWarning {
                path: path.to_string(),
                message: format!("unknown key '{section}.{key}'"),
            });
        }
    }
}

// -- parsing and resolution -------------------------------------------------

fn parse_and_resolve(
    id: &ThemeId,
    source: &str,
    path: &str,
) -> Result<(ThemeData, Vec<ThemeWarning>), ThemeError> {
    let value = toml::from_str::<toml::Value>(source).map_err(|error| ThemeError {
        path: path.to_string(),
        message: error.to_string(),
    })?;
    let mut warnings = Vec::new();
    warn_unknown_keys(&value, path, &mut warnings);
    let doc = doc_from_value(&value).map_err(|message| ThemeError {
        path: path.to_string(),
        message,
    })?;
    let theme = resolve_doc(id, &doc).map_err(|message| ThemeError {
        path: path.to_string(),
        message,
    })?;
    Ok((theme, warnings))
}

fn doc_from_value(value: &toml::Value) -> Result<ThemeDoc, String> {
    let schema = value
        .get("schema")
        .and_then(|schema| schema.as_integer())
        .ok_or_else(|| "missing 'schema'".to_string())?;
    if schema != SCHEMA as i64 {
        return Err(format!("unsupported schema {schema} (expected {SCHEMA})"));
    }
    ThemeDoc::deserialize(value.clone()).map_err(|error| error.to_string())
}

fn resolve_doc(id: &ThemeId, doc: &ThemeDoc) -> Result<ThemeData, String> {
    let name = doc
        .meta
        .name
        .clone()
        .ok_or_else(|| "missing 'meta.name'".to_string())?;
    let scheme = match doc.meta.scheme.as_deref() {
        Some("dark") => Scheme::Dark,
        Some("light") => Scheme::Light,
        Some(other) => {
            return Err(format!(
                "meta.scheme must be 'dark' or 'light', got '{other}'"
            ));
        }
        None => return Err("missing 'meta.scheme'".to_string()),
    };

    let foundation = &doc.foundation;
    let bg = required_colour(&foundation.bg, "foundation.bg")?;
    let panel = required_colour(&foundation.panel, "foundation.panel")?;
    let panel_alt = required_colour(&foundation.panel_alt, "foundation.panel_alt")?;
    let surface = required_colour(&foundation.surface, "foundation.surface")?;
    let border = required_colour(&foundation.border, "foundation.border")?;
    let text = required_colour(&foundation.text, "foundation.text")?;
    let muted = required_colour(&foundation.muted, "foundation.muted")?;

    let accent = optional_colour(&doc.semantic.accent, "semantic.accent")?
        .unwrap_or_else(|| mix(panel, text, 0.60));
    let danger = optional_colour(&doc.semantic.danger, "semantic.danger")?
        .unwrap_or_else(|| mix(panel, 0xff5f6a, 0.85));
    let warn = optional_colour(&doc.semantic.warn, "semantic.warn")?
        .unwrap_or_else(|| mix(panel, 0xf2c14e, 0.85));
    let info = optional_colour(&doc.semantic.info, "semantic.info")?
        .unwrap_or_else(|| mix(panel, 0x6cb6ff, 0.85));

    let explicit_ansi = match &doc.terminal.ansi {
        Some(values) => {
            if values.len() != 16 {
                return Err(format!(
                    "terminal.ansi must have 16 entries, got {}",
                    values.len()
                ));
            }
            let mut parsed = [0u32; 16];
            for (index, value) in values.iter().enumerate() {
                parsed[index] = parse_colour(value, &format!("terminal.ansi[{index}]"))?;
            }
            Some(parsed)
        }
        None => None,
    };

    let base_ansi = match explicit_ansi {
        Some(ansi) => [ansi[1], ansi[2], ansi[3], ansi[4], ansi[5], ansi[6]],
        None => [
            danger,
            mix(panel, 0x8bd49c, 0.85),
            warn,
            info,
            mix(accent, text, 0.25),
            mix(info, text, 0.25),
        ],
    };
    let success =
        optional_colour(&doc.semantic.success, "semantic.success")?.unwrap_or(base_ansi[1]);

    let mut palette = derive_palette(&PaletteInputs {
        scheme,
        bg,
        panel,
        panel_alt,
        surface,
        border,
        text,
        muted,
        accent,
        danger,
        warn,
        info,
        success,
        ansi: base_ansi,
    });

    if let Some(ansi) = explicit_ansi {
        for (target, value) in palette.terminal.ansi.iter_mut().zip(ansi) {
            *target = Rgb::from_hex(value);
        }
    }
    if let Some(cursor) = optional_colour(&doc.terminal.cursor, "terminal.cursor")? {
        palette.terminal.cursor = Rgb::from_hex(cursor);
    }
    if let Some(background) = optional_colour(&doc.terminal.background, "terminal.background")? {
        palette.terminal.background = Rgb::from_hex(background);
    }
    if let Some(foreground) = optional_colour(&doc.terminal.foreground, "terminal.foreground")? {
        palette.terminal.foreground = Rgb::from_hex(foreground);
    }

    apply_components(&doc.components, &mut palette)?;

    let mut metrics = UiMetrics::default();
    if let Some(value) = doc.metrics.radius_sm {
        metrics.radius_sm = value;
    }
    if let Some(value) = doc.metrics.radius_md {
        metrics.radius_md = value;
    }
    if let Some(value) = doc.metrics.border_width {
        metrics.border_width = value;
    }
    if let Some(value) = doc.metrics.terminal_padding {
        metrics.terminal_padding = value;
    }
    if let Some(value) = doc.metrics.scrollbar_width {
        metrics.scrollbar_width = value;
    }

    let mut motion = MotionSpec::default();
    if let Some(value) = doc.motion.enabled {
        motion.enabled = value;
    }
    if let Some(value) = doc.motion.duration_ms {
        if value > MOTION_MAX_MS {
            return Err(format!(
                "motion.duration_ms must be at most {MOTION_MAX_MS}, got {value}"
            ));
        }
        motion.duration_ms = value;
    }
    if let Some(key) = doc.motion.easing.as_deref() {
        motion.easing = MotionEasing::from_key(key).ok_or_else(|| {
            format!(
                "motion.easing must be one of linear/ease-in/ease-out/ease-in-out/spring, got '{key}'"
            )
        })?;
    }

    // Syntax colours are optional per theme; an omitted token is derived from
    // the palette (accent for keywords, ANSI for the rest) so the Markdown
    // preview and the diff view always have something to paint with.
    let hex = |color: Rgb| ((color.r as u32) << 16) | ((color.g as u32) << 8) | color.b as u32;
    let ansi = |index: usize| hex(palette.terminal.ansi[index]);
    let syntax = SyntaxColors {
        keyword: optional_colour(&doc.syntax.keyword, "syntax.keyword")?.unwrap_or(palette.accent),
        string: optional_colour(&doc.syntax.string, "syntax.string")?.unwrap_or_else(|| ansi(2)),
        comment: optional_colour(&doc.syntax.comment, "syntax.comment")?.unwrap_or(palette.muted),
        number: optional_colour(&doc.syntax.number, "syntax.number")?.unwrap_or_else(|| ansi(3)),
        function: optional_colour(&doc.syntax.function, "syntax.function")?
            .unwrap_or_else(|| ansi(4)),
        ty: optional_colour(&doc.syntax.ty, "syntax.type")?.unwrap_or_else(|| ansi(6)),
        constant: optional_colour(&doc.syntax.constant, "syntax.constant")?
            .unwrap_or_else(|| ansi(5)),
        invalid: optional_colour(&doc.syntax.invalid, "syntax.invalid")?.unwrap_or(palette.danger),
    };

    let material = doc.material.as_ref().map(|material| Material {
        window_alpha: material
            .window_alpha
            .unwrap_or(Material::DEFAULT_WINDOW_ALPHA)
            .clamp(Material::MIN_WINDOW_ALPHA, 1.0),
    });

    Ok(ThemeData {
        id: id.clone(),
        name,
        scheme,
        author: doc.meta.author.clone(),
        font_family: doc.meta.font_family.clone(),
        palette,
        metrics,
        motion,
        syntax,
        material,
    })
}

fn required_colour(raw: &Option<String>, field: &str) -> Result<u32, String> {
    match raw {
        Some(raw) => parse_colour(raw, field),
        None => Err(format!("missing '{field}'")),
    }
}

fn optional_colour(raw: &Option<String>, field: &str) -> Result<Option<u32>, String> {
    raw.as_deref()
        .map(|raw| parse_colour(raw, field))
        .transpose()
}

/// Parse `#rrggbb`. Alpha is not allowed: themes describe opaque display
/// colours, and the renderer applies transparency where it needs it.
fn parse_colour(raw: &str, field: &str) -> Result<u32, String> {
    let hex = raw
        .strip_prefix('#')
        .ok_or_else(|| format!("{field}: colour must start with '#', got '{raw}'"))?;
    if hex.len() != 6 || !hex.chars().all(|char| char.is_ascii_hexdigit()) {
        return Err(format!("{field}: expected #rrggbb, got '{raw}'"));
    }
    u32::from_str_radix(hex, 16).map_err(|error| format!("{field}: {error}"))
}

fn apply_components(components: &Components, palette: &mut UiPalette) -> Result<(), String> {
    macro_rules! set {
        ($field:ident) => {
            if let Some(value) = optional_colour(
                &components.$field,
                concat!("components.", stringify!($field)),
            )? {
                palette.$field = value;
            }
        };
    }
    set!(bg);
    set!(panel);
    set!(panel_alt);
    set!(editor_bg);
    set!(input_bg);
    set!(hover);
    set!(hover_strong);
    set!(selected);
    set!(selection_bg);
    set!(tab_active_bg);
    set!(tab_inactive_bg);
    set!(border);
    set!(border_soft);
    set!(border_strong);
    set!(separator);
    set!(text);
    set!(text_secondary);
    set!(muted);
    set!(faint);
    set!(dim);
    set!(disabled);
    set!(accent);
    set!(accent_hover);
    set!(accent_bg);
    set!(accent_bg_dim);
    set!(accent_border);
    set!(accent_border_strong);
    set!(danger);
    set!(danger_text);
    set!(danger_bg);
    set!(danger_border);
    set!(warn);
    set!(warn_bg);
    set!(success_text);
    set!(diff_added_bg);
    set!(diff_removed_bg);
    set!(diff_added_highlight_bg);
    set!(diff_removed_highlight_bg);
    set!(info);
    set!(overlay);
    Ok(())
}

/// A built-in theme as [`ThemeData`], used by tests and by callers that need
/// the resolved form without spelling out the key.
pub fn builtin_data(theme: Theme) -> Option<ThemeData> {
    let id = ThemeId::from(theme);
    builtins().themes.into_iter().find(|theme| theme.id == id)
}

/// Kept for the parity test: the built-in Rust spec for a theme.
#[cfg(test)]
fn rust_catalogue() -> Vec<&'static crate::ThemeSpec> {
    crate::CATALOG.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique directory under the system temp dir. Callers create it and
    /// remove it themselves so a failed assertion leaves the files for
    /// inspection.
    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "cob-theme-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// `docs/theme.schema.json` is what an editor completes against. It must
    /// list exactly the keys the parser accepts, or a valid theme shows a red
    /// squiggle (and a typo shows none).
    #[test]
    fn the_published_json_schema_matches_the_parser_keys() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/theme.schema.json");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let schema: serde_json::Value = serde_json::from_str(&source).expect("valid JSON schema");

        let properties = |value: &serde_json::Value| -> Vec<String> {
            value
                .as_object()
                .expect("object schema")
                .keys()
                .cloned()
                .collect()
        };
        let top = properties(&schema["properties"]);
        let mut top_keys: Vec<String> = TOP_KEYS.iter().map(|key| key.to_string()).collect();
        let mut top_schema = top;
        top_keys.sort();
        top_schema.sort();
        assert_eq!(top_keys, top_schema, "top-level keys drifted");

        for (section, keys) in [
            ("meta", META_KEYS),
            ("foundation", FOUNDATION_KEYS),
            ("semantic", SEMANTIC_KEYS),
            ("components", COMPONENT_KEYS),
            ("terminal", TERMINAL_KEYS),
            ("metrics", METRICS_KEYS),
            ("motion", MOTION_KEYS),
            ("syntax", SYNTAX_KEYS),
            ("material", MATERIAL_KEYS),
        ] {
            let mut expected: Vec<String> = keys.iter().map(|key| key.to_string()).collect();
            let mut actual = properties(&schema["$defs"][section]["properties"]);
            expected.sort();
            actual.sort();
            assert_eq!(expected, actual, "{section} keys drifted");
        }
    }

    #[test]
    fn every_builtin_toml_resolves() {
        let loaded = builtins();
        assert!(
            loaded.errors.is_empty(),
            "built-in theme errors: {:?}",
            loaded.errors
        );
        // A built-in may be data-only (Proof, Ink) and have no `Theme` variant,
        // so the legacy catalogue is a subset of the compiled-in themes, not
        // an exhaustive list of them.
        assert!(loaded.themes.len() >= Theme::ALL.len());
        for theme in Theme::ALL {
            let id = ThemeId::from(theme);
            assert!(loaded.get(&id).is_some(), "missing built-in theme {id}");
        }
        let mut ids: Vec<String> = loaded
            .themes
            .iter()
            .map(|theme| theme.id.to_string())
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), loaded.themes.len(), "duplicate built-in ids");
    }

    /// The data-driven catalogue must resolve to exactly the same palette as
    /// the Rust catalogue it was generated from.
    #[test]
    fn builtin_toml_matches_the_rust_catalogue() {
        let loaded = builtins();
        for spec in rust_catalogue() {
            let id = ThemeId::builtin(spec.theme.key());
            let theme = loaded.get(&id).expect("built-in theme present");
            assert_eq!(theme.name, spec.name, "{}", spec.name);
            assert_eq!(theme.palette, spec.palette(), "{}", spec.name);
        }
    }

    #[test]
    fn a_user_theme_resolves_from_foundation_and_semantic() {
        let source = r##"
schema = 1

[meta]
name = "Aurora"
scheme = "dark"

[foundation]
bg = "#0b0e14"
panel = "#11151c"
panel_alt = "#0e1218"
surface = "#161c25"
border = "#1f2733"
text = "#d7dde7"
muted = "#8a94a6"

[semantic]
accent = "#7ad7ff"
danger = "#ff6b81"
warn = "#f2c14e"
info = "#7aa2f7"
"##;
        let (theme, warnings) =
            parse_and_resolve(&ThemeId::user("aurora"), source, "aurora.toml").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(theme.name, "Aurora");
        assert_eq!(theme.scheme, Scheme::Dark);
        assert_eq!(theme.palette.accent, 0x7ad7ff);
        assert_eq!(theme.palette.terminal.ansi.len(), 16);
        assert_eq!(theme.metrics, UiMetrics::default());
    }

    /// `[material]` opts a theme into a translucent window. A missing section
    /// keeps the solid window; an empty section uses the default opacity; an
    /// out-of-range value is clamped rather than rejected.
    #[test]
    fn material_is_optional_and_clamped() {
        let base = r##"
schema = 1

[meta]
name = "Glass"
scheme = "dark"

[foundation]
bg = "#0b0e14"
panel = "#11151c"
panel_alt = "#0e1218"
surface = "#161c25"
border = "#1f2733"
text = "#d7dde7"
muted = "#8a94a6"
"##;
        let solid = parse_and_resolve(&ThemeId::user("glass"), base, "glass.toml")
            .unwrap()
            .0;
        assert_eq!(solid.material, None);

        let section = format!("{base}\n[material]\n");
        let empty = parse_and_resolve(&ThemeId::user("glass"), &section, "glass.toml")
            .unwrap()
            .0;
        assert_eq!(
            empty.material.map(|material| material.window_alpha),
            Some(Material::DEFAULT_WINDOW_ALPHA)
        );

        let tuned = format!("{base}\n[material]\nwindow_alpha = 0.62\n");
        let value = parse_and_resolve(&ThemeId::user("glass"), &tuned, "glass.toml")
            .unwrap()
            .0;
        assert_eq!(
            value.material.map(|material| material.window_alpha),
            Some(0.62)
        );

        let clamped = format!("{base}\n[material]\nwindow_alpha = 0.0\n");
        let floor = parse_and_resolve(&ThemeId::user("glass"), &clamped, "glass.toml")
            .unwrap()
            .0;
        assert_eq!(
            floor.material.map(|material| material.window_alpha),
            Some(Material::MIN_WINDOW_ALPHA)
        );
    }

    /// The Frosted window switch is a per-machine setting, so the theme only
    /// has to opt in. Every built-in must do that: otherwise the toggle looks
    /// broken for every theme except the one that declared the section.
    #[test]
    fn every_builtin_theme_supports_the_frosted_window() {
        for theme in builtins().themes {
            let Some(material) = theme.material else {
                panic!("{} does not declare [material]", theme.id);
            };
            assert!(
                (Material::MIN_WINDOW_ALPHA..=1.0).contains(&material.window_alpha),
                "{} window_alpha {} is out of range",
                theme.id,
                material.window_alpha
            );
        }
    }

    #[test]
    fn a_theme_can_tune_every_layout_metric() {
        let source = r##"
schema = 1

[meta]
name = "Dense"
scheme = "dark"

[foundation]
bg = "#0b0e14"
panel = "#11151c"
panel_alt = "#0e1218"
surface = "#161c25"
border = "#1f2733"
text = "#d7dde7"
muted = "#8a94a6"

[semantic]
accent = "#7ad7ff"
danger = "#ff6b81"
warn = "#f2c14e"
info = "#7aa2f7"

[metrics]
radius_sm = 2.0
radius_md = 3.0
border_width = 2.0
terminal_padding = 0.0
scrollbar_width = 12.0
"##;
        let (theme, warnings) =
            parse_and_resolve(&ThemeId::user("dense"), source, "dense.toml").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            theme.metrics,
            UiMetrics {
                radius_sm: 2.0,
                radius_md: 3.0,
                border_width: 2.0,
                terminal_padding: 0.0,
                scrollbar_width: 12.0,
            }
        );
    }

    /// Motion is display data with a usable default: a theme that says nothing
    /// about it still gets the shipped transition policy, so omitting
    /// `[motion]` is not an error.
    #[test]
    fn motion_defaults_when_the_section_is_omitted() {
        let theme = builtin_data(Theme::CobDeck).expect("built-in theme");
        assert_eq!(theme.motion, MotionSpec::default());
        assert!(theme.motion.enabled);
        assert_eq!(theme.motion.easing, MotionEasing::EaseOut);
    }

    #[test]
    fn a_theme_can_tune_motion() {
        let source = r##"
schema = 1

[meta]
name = "Calm"
scheme = "dark"

[foundation]
bg = "#0b0e14"
panel = "#11151c"
panel_alt = "#0e1218"
surface = "#161c25"
border = "#1f2733"
text = "#d7dde7"
muted = "#8a94a6"

[motion]
enabled = false
duration_ms = 0
easing = "spring"
"##;
        let (theme, warnings) =
            parse_and_resolve(&ThemeId::user("calm"), source, "calm.toml").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            theme.motion,
            MotionSpec {
                enabled: false,
                duration_ms: 0,
                easing: MotionEasing::Spring,
            }
        );
    }

    #[test]
    fn an_unknown_easing_is_reported() {
        let source = r##"
schema = 1

[meta]
name = "Bouncy"
scheme = "dark"

[foundation]
bg = "#000000"
panel = "#111111"
panel_alt = "#121212"
surface = "#131313"
border = "#141414"
text = "#ffffff"
muted = "#888888"

[motion]
easing = "bounce"
"##;
        let error = parse_and_resolve(&ThemeId::user("bouncy"), source, "bouncy.toml").unwrap_err();
        assert!(error.message.contains("motion.easing"), "{error}");
    }

    #[test]
    fn an_absurd_motion_duration_is_rejected() {
        let source = r##"
schema = 1

[meta]
name = "Slow"
scheme = "dark"

[foundation]
bg = "#000000"
panel = "#111111"
panel_alt = "#121212"
surface = "#131313"
border = "#141414"
text = "#ffffff"
muted = "#888888"

[motion]
duration_ms = 9000
"##;
        let error = parse_and_resolve(&ThemeId::user("slow"), source, "slow.toml").unwrap_err();
        assert!(error.message.contains("duration_ms"), "{error}");
    }

    #[test]
    fn extends_inherits_and_overrides() {
        let dir = temp_dir("extends");
        std::fs::create_dir_all(&dir).unwrap();
        let base = r##"
schema = 1

[meta]
name = "Base"
scheme = "dark"

[foundation]
bg = "#000000"
panel = "#111111"
panel_alt = "#121212"
surface = "#131313"
border = "#141414"
text = "#ffffff"
muted = "#888888"

[semantic]
accent = "#00ff00"
"##;
        let child = r##"
schema = 1

[meta]
name = "Child"
scheme = "dark"
extends = "base"

[semantic]
accent = "#ff0000"
"##;
        std::fs::write(dir.join("base.toml"), base).unwrap();
        std::fs::write(dir.join("child.toml"), child).unwrap();
        let loaded = load_dir(&dir);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let child = loaded
            .get(&ThemeId::user("child"))
            .expect("child theme resolves through its parent");
        assert_eq!(child.palette.accent, 0xff0000);
        assert_eq!(child.palette.bg, 0x000000);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_bad_file_does_not_stop_the_others() {
        let dir = temp_dir("bad-file");
        std::fs::create_dir_all(&dir).unwrap();
        let good = r##"
schema = 1

[meta]
name = "Good"
scheme = "dark"

[foundation]
bg = "#000000"
panel = "#111111"
panel_alt = "#121212"
surface = "#131313"
border = "#141414"
text = "#ffffff"
muted = "#888888"
"##;
        std::fs::write(dir.join("good.toml"), good).unwrap();
        std::fs::write(dir.join("bad.toml"), "schema = 1\n[meta]\nname = 3\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();

        let loaded = load_dir(&dir);
        assert_eq!(loaded.themes.len(), 1);
        assert_eq!(loaded.themes[0].name, "Good");
        assert_eq!(loaded.errors.len(), 1);
        assert!(loaded.errors[0].path.ends_with("bad.toml"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_bad_colour_is_reported() {
        let source = r##"
schema = 1

[meta]
name = "Bad"
scheme = "dark"

[foundation]
bg = "not-a-colour"
panel = "#111111"
panel_alt = "#121212"
surface = "#131313"
border = "#141414"
text = "#ffffff"
muted = "#888888"
"##;
        let error = parse_and_resolve(&ThemeId::user("bad"), source, "bad.toml").unwrap_err();
        assert!(error.message.contains("foundation.bg"), "{error}");
    }

    #[test]
    fn ansi_must_have_sixteen_entries() {
        let source = r##"
schema = 1

[meta]
name = "Ansi"
scheme = "dark"

[foundation]
bg = "#000000"
panel = "#111111"
panel_alt = "#121212"
surface = "#131313"
border = "#141414"
text = "#ffffff"
muted = "#888888"

[terminal]
ansi = ["#000000"]
"##;
        let error = parse_and_resolve(&ThemeId::user("ansi"), source, "ansi.toml").unwrap_err();
        assert!(error.message.contains("16 entries"), "{error}");
    }

    #[test]
    fn an_unknown_key_is_a_warning_not_an_error() {
        let source = r##"
schema = 1

[meta]
name = "Warn"
scheme = "dark"

[foundation]
bg = "#000000"
panel = "#111111"
panel_alt = "#121212"
surface = "#131313"
border = "#141414"
text = "#ffffff"
muted = "#888888"

[foundation.extra]
nope = true
"##;
        let (_, warnings) = parse_and_resolve(&ThemeId::user("warn"), source, "warn.toml").unwrap();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.message.contains("foundation.extra")),
            "{warnings:?}"
        );
    }

    #[test]
    fn an_extends_cycle_is_rejected() {
        let dir = temp_dir("cycle");
        std::fs::create_dir_all(&dir).unwrap();
        let a = r##"
schema = 1

[meta]
name = "A"
scheme = "dark"
extends = "b"

[foundation]
bg = "#000000"
"##;
        let b = r##"
schema = 1

[meta]
name = "B"
scheme = "dark"
extends = "a"

[foundation]
bg = "#000000"
"##;
        std::fs::write(dir.join("a.toml"), a).unwrap();
        std::fs::write(dir.join("b.toml"), b).unwrap();
        let loaded = load_dir(&dir);
        assert!(
            loaded
                .errors
                .iter()
                .any(|error| error.message.contains("cycle")),
            "{:?}",
            loaded.errors
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn builtin_theme_extends_works() {
        let dir = temp_dir("builtin-extends");
        std::fs::create_dir_all(&dir).unwrap();
        let source = r##"
schema = 1

[meta]
name = "CobDeck Warmer"
scheme = "dark"
extends = "cobdeck"

[foundation]
bg = "#101010"
"##;
        std::fs::write(dir.join("warmer.toml"), source).unwrap();
        let loaded = load_dir(&dir);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let theme = loaded
            .get(&ThemeId::user("warmer"))
            .expect("theme extends the built-in catalogue");
        assert_eq!(theme.palette.bg, 0x101010);
        // Inherited from the built-in theme.
        assert_eq!(theme.palette.panel, crate::spec(Theme::CobDeck).panel);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Themes deleted from the built-in catalogue must not survive as dead
    /// settings keys; a user file with the same name is unaffected.
    #[test]
    fn removed_builtin_keys_fall_back_to_the_default() {
        for key in [
            "nord",
            "gruvbox-dark",
            "gruvbox-light",
            "solarized-dark",
            "solarized-light",
        ] {
            let id: ThemeId =
                serde_json::from_str(&format!("\"{key}\"")).expect("theme id deserializes");
            assert_eq!(id, ThemeId::default(), "{key}");
        }
        let user: ThemeId =
            serde_json::from_str("\"file:nord\"").expect("user theme id deserializes");
        assert_eq!(user, ThemeId::user("nord"));
    }

    #[test]
    fn theme_id_roundtrips() {
        assert_eq!(ThemeId::from(Theme::TokyoNight).as_str(), "tokyo-night");
        assert_eq!(ThemeId::user("aurora").as_str(), "file:aurora");
        assert!(ThemeId::user("aurora").is_user());
        assert_eq!(ThemeId::user("aurora").stem(), Some("aurora"));
    }
}
