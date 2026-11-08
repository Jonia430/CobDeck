//! Built-in color themes and the process-wide active palette.
//!
//! The theme data itself lives in `cob-theme` (display data, no `gpui`); this
//! module is the render-side adapter: it keeps the active snapshot for the
//! process and turns RGB values into GPUI colours. Every painted colour in the
//! application comes from a [`ThemeSnapshot`], so a theme switch repaints the
//! whole shell — panels, editor, dialogs and the terminal ANSI palette —
//! without restarting anything. Models that outlive a frame hold a
//! [`cob_theme::Tone`] and resolve it here at paint time.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use cob_term::Palette as TerminalPalette;
use gpui::Rgba;

pub use cob_theme::{
    Scheme, SyntaxColors, SyntaxToken, ThemeError, ThemeId, ThemeWarning, Tone, UiMetrics,
    UiPalette, mix, tone_color,
};

/// One immutable application of a theme: everything a paint needs, taken
/// together. Render code reads it instead of the process-wide accessors, so a
/// frame can never mix colours from two themes and a window can be painted
/// deterministically in a test. `revision` changes on every apply, so a cached
/// model can compare it instead of holding a colour.
#[derive(Clone, Debug)]
pub struct ThemeSnapshot {
    pub revision: u64,
    /// The resolved theme (id, name, metrics, syntax, palette).
    pub data: Arc<cob_theme::ThemeData>,
}

impl ThemeSnapshot {
    fn new(data: cob_theme::ThemeData) -> Self {
        let revision = LAST_REVISION.fetch_add(1, Ordering::Relaxed) + 1;
        Self {
            revision,
            data: Arc::new(data),
        }
    }

    /// The ANSI palette the terminal actor resolves cells with.
    pub fn terminal(&self) -> TerminalPalette {
        self.data.palette.terminal.clone()
    }

    /// The RGB a semantic [`Tone`] paints with in this snapshot.
    pub fn tone(&self, tone: Tone) -> u32 {
        tone_color(&self.data.palette, tone)
    }

    /// The resolved syntax colours (Markdown code blocks, diff text).
    pub fn syntax(&self) -> &SyntaxColors {
        &self.data.syntax
    }

    /// Radii, paddings and scrollbar width. Read together with the palette so
    /// a frame never mixes metrics from two themes.
    pub fn metrics(&self) -> &UiMetrics {
        &self.data.metrics
    }

    /// The font family the theme asks for, if any. The app resolves it against
    /// the text system and falls back to the bundled Nerd Font.
    pub fn font_family(&self) -> Option<&str> {
        self.data.font_family.as_deref()
    }

    /// The modal scrim: the window background at 80% opacity.
    pub fn overlay(&self) -> Rgba {
        with_alpha(self.data.palette.overlay, 0xcc)
    }

    /// Translucent window background used by the "process exited" badge.
    pub fn bg_overlay(&self) -> Rgba {
        with_alpha(self.data.palette.bg, 0xe0)
    }
}

/// Field access (`theme.accent`) reads the UI palette directly.
impl Deref for ThemeSnapshot {
    type Target = UiPalette;

    fn deref(&self) -> &Self::Target {
        &self.data.palette
    }
}

struct ActiveTheme {
    snapshot: Arc<ThemeSnapshot>,
}

static LAST_REVISION: AtomicU64 = AtomicU64::new(0);

static ACTIVE: LazyLock<RwLock<ActiveTheme>> = LazyLock::new(|| {
    let mut themes = cob_theme::builtins().themes;
    let data = themes
        .drain(..)
        .next()
        .expect("the built-in theme catalogue cannot be empty");
    RwLock::new(ActiveTheme {
        snapshot: Arc::new(ThemeSnapshot::new(data)),
    })
});

/// The loaded catalogue plus the last load's diagnostics.
struct Catalog {
    dir: PathBuf,
    themes: Arc<Vec<cob_theme::ThemeData>>,
    errors: Vec<cob_theme::ThemeError>,
    warnings: Vec<cob_theme::ThemeWarning>,
}

static CATALOG: LazyLock<RwLock<Catalog>> = LazyLock::new(|| {
    let builtins = cob_theme::builtins();
    RwLock::new(Catalog {
        dir: PathBuf::new(),
        themes: Arc::new(builtins.themes),
        errors: builtins.errors,
        warnings: builtins.warnings,
    })
});

fn catalog_read() -> std::sync::RwLockReadGuard<'static, Catalog> {
    CATALOG
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn catalog_write() -> std::sync::RwLockWriteGuard<'static, Catalog> {
    CATALOG
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read() -> std::sync::RwLockReadGuard<'static, ActiveTheme> {
    ACTIVE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Load the built-in catalogue plus user themes from `dir`, then apply `id`.
pub fn configure(dir: &Path, id: &ThemeId) -> Arc<ThemeSnapshot> {
    let loaded = cob_theme::load_all(dir);
    {
        let mut catalog = catalog_write();
        catalog.dir = dir.to_path_buf();
        catalog.themes = Arc::new(loaded.themes);
        catalog.errors = loaded.errors;
        catalog.warnings = loaded.warnings;
    }
    set_theme_id(id)
}

/// Re-scan the configured theme directory and re-apply `id`.
pub fn reload(id: &ThemeId) -> Arc<ThemeSnapshot> {
    let dir = catalog_read().dir.clone();
    if dir.as_os_str().is_empty() {
        return set_theme_id(id);
    }
    configure(&dir, id)
}

/// Apply a theme by id. An unknown id keeps the default palette and leaves the
/// stored key alone, so restoring the theme file makes it active on reload.
pub fn set_theme_id(id: &ThemeId) -> Arc<ThemeSnapshot> {
    let catalog = catalog_read();
    let data = catalog
        .themes
        .iter()
        .find(|theme| &theme.id == id)
        .or_else(|| catalog.themes.first())
        .cloned();
    drop(catalog);
    let Some(data) = data else {
        return snapshot();
    };
    let mut active = ACTIVE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Re-applying an unchanged theme must not bump the revision: caches keyed
    // on it would otherwise rebuild on every settings-page open.
    if active.snapshot.data.as_ref() == &data {
        return active.snapshot.clone();
    }
    let snapshot = Arc::new(ThemeSnapshot::new(data));
    active.snapshot = snapshot.clone();
    snapshot
}

/// The palette, metrics and syntax colours currently in effect. Callers that
/// paint should hold this rather than the process-wide accessors.
pub fn snapshot() -> Arc<ThemeSnapshot> {
    read().snapshot.clone()
}

/// Every theme the settings page can offer, built-in and user-defined.
pub fn catalog() -> Arc<Vec<cob_theme::ThemeData>> {
    catalog_read().themes.clone()
}

/// Diagnostics from the last load, for the settings page's expandable banner.
/// Errors never stop the catalogue from loading; they are reported here with
/// the file path and the parser message.
pub fn diagnostics() -> (Vec<ThemeError>, Vec<ThemeWarning>) {
    let catalog = catalog_read();
    (catalog.errors.clone(), catalog.warnings.clone())
}

/// The directory user themes are loaded from. `None` until `configure` ran
/// (the built-in-only default), so "Open themes folder" can stay inert instead
/// of opening the process working directory.
pub fn directory() -> Option<PathBuf> {
    let dir = catalog_read().dir.clone();
    (!dir.as_os_str().is_empty()).then_some(dir)
}

/// Blend two colors, `t == 0` keeping `a` and `t == 1` returning `b`. Used to
/// dim aggregated decorations (for example a directory's Git status).
pub fn blend(a: u32, b: u32, t: f32) -> u32 {
    mix(a, b, t)
}

fn with_alpha(hex: u32, alpha: u8) -> Rgba {
    Rgba {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: alpha as f32 / 255.0,
    }
}

#[cfg(test)]
mod tests {
    /// Before `configure` runs the catalogue is the built-in set: nothing to
    /// report and no user directory to open, so the settings banner stays
    /// hidden instead of pointing at an empty path.
    #[test]
    fn diagnostics_are_empty_until_a_theme_directory_is_configured() {
        let (errors, warnings) = super::diagnostics();
        assert!(errors.is_empty());
        assert!(warnings.is_empty());
        assert_eq!(super::directory(), None);
    }

    /// Every colour must come from the theme, so changing a theme repaints the
    /// UI without touching feature code. `theme.rs` is no longer where the
    /// values live (`cob-theme` is), but it is the only app-side module allowed
    /// to convert RGB into `gpui` colours; a literal elsewhere means the
    /// display layer can no longer be swapped from data alone.
    #[test]
    fn no_colour_literals_outside_theme() {
        /// Files allowed to define colours, each with a reason.
        const ALLOWED: &[&str] = &["theme.rs"];

        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read source directory") {
                let path = entry.expect("read directory entry").path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }

        /// A 6- or 8-digit hex literal is a colour; shorter values are masks,
        /// shifts and offsets, which are not display data.
        fn has_colour_literal(line: &str) -> bool {
            let bytes = line.as_bytes();
            let mut index = 0;
            while index + 2 < bytes.len() {
                if bytes[index] == b'0' && bytes[index + 1] == b'x' {
                    let mut end = index + 2;
                    while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                        end += 1;
                    }
                    let digits = end - (index + 2);
                    if digits == 6 || digits == 8 {
                        return true;
                    }
                    index = end;
                } else {
                    index += 1;
                }
            }
            false
        }

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect(&root, &mut files);

        let mut offenders = Vec::new();
        for path in &files {
            let allowed = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| ALLOWED.contains(&name));
            if allowed {
                continue;
            }
            let source = std::fs::read_to_string(path).expect("read source file");
            for (number, line) in source.lines().enumerate() {
                if has_colour_literal(line) {
                    offenders.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "colour literals outside theme.rs (use theme::* and rgba): {offenders:?}"
        );
    }
}
