//! Theme files and the process-wide active palette.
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
    Material, MotionEasing, MotionSpec, Scheme, SyntaxColors, SyntaxToken, ThemeError, ThemeId,
    ThemeWarning, Tone, UiMetrics, UiPalette, mix, tone_color,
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
    /// The window-material alpha the window that derived this snapshot paints
    /// with, or `None` when its window is solid. The backdrop result is per
    /// window (and so is the opacity setting), while the theme data is not, so
    /// this field is per-window: state fills read it to tint the glass instead
    /// of painting opaque slabs over it. `data` and `revision` stay shared, so
    /// caches keyed on the revision are unaffected.
    glass: Option<u8>,
    /// Whether the selection highlight this window paints sits on an opaque
    /// plane (no frosted editor surface, or the window is not blurred). Like
    /// `glass`, this is per-window state derived from the material in effect;
    /// the theme's own fill is strengthened on an opaque plane, where nothing
    /// separates the selection from the background behind it.
    selection_opaque: bool,
}

impl ThemeSnapshot {
    pub(crate) fn new(data: cob_theme::ThemeData) -> Self {
        let revision = LAST_REVISION.fetch_add(1, Ordering::Relaxed) + 1;
        Self {
            revision,
            data: Arc::new(data),
            glass: None,
            selection_opaque: false,
        }
    }

    /// The alpha of the window material this snapshot's window paints with;
    /// `None` when the window is solid (setting off, theme without
    /// `[material]`, 100% opacity or a platform backdrop that failed).
    pub fn glass(&self) -> Option<u8> {
        self.glass
    }

    /// The same theme recorded for a window whose material is (or is not)
    /// active, together with whether text selection sits on an opaque plane.
    /// Both are per-window: the theme data is shared and the revision is kept,
    /// so this is a per-window view, not a second theme. Re-deriving with the
    /// same state returns the snapshot itself, so the render path can call it
    /// every frame.
    pub fn with_material(self: &Arc<Self>, glass: Option<u8>, selection_opaque: bool) -> Arc<Self> {
        if self.glass == glass && self.selection_opaque == selection_opaque {
            return self.clone();
        }
        Arc::new(Self {
            revision: self.revision,
            data: self.data.clone(),
            glass,
            selection_opaque,
        })
    }

    /// The text-selection fill for this window's content surface. An opaque
    /// plane gets a stronger fill, because nothing translucent separates the
    /// selection from the background behind it.
    pub fn selection(&self) -> u32 {
        self.data.palette.selection_fill(!self.selection_opaque)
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

    /// The theme's motion policy. The render layer may still turn transitions
    /// off (operating-system reduced motion, frame-budget gate); this is only
    /// what the theme asks for.
    pub fn motion(&self) -> MotionSpec {
        self.data.motion
    }

    /// The window material the theme asks for, if any. `None` is a solid
    /// window; the app setting can still force solid even when this is set.
    pub fn material(&self) -> Option<Material> {
        self.data.material
    }

    /// The chrome opacity as a byte, for `translucent`. `None` when the theme
    /// does not request a material. `opacity` is the user's per-machine
    /// override (`settings.window_opacity`); `None` follows the theme.
    pub fn window_alpha_with(&self, opacity: Option<f32>) -> Option<u8> {
        self.data.material.map(|material| {
            let fraction = opacity.unwrap_or(material.window_alpha);
            (fraction.clamp(0.0, 1.0) * 255.0).round() as u8
        })
    }

    /// The chrome opacity the theme asks for, without a user override.
    pub fn window_alpha(&self) -> Option<u8> {
        self.window_alpha_with(None)
    }

    /// A shadow colour derived from the theme background, so an elevation can
    /// never be a hard-coded black that vanishes on a light theme.
    pub fn shadow(&self, alpha: u8) -> Rgba {
        with_alpha(mix(self.data.palette.bg, 0x000000, 0.72), alpha)
    }

    /// A palette colour with an explicit opacity. Used for translucent
    /// floating surfaces (`panel` at 95%).
    pub fn translucent(&self, hex: u32, alpha: u8) -> Rgba {
        with_alpha(hex, alpha)
    }

    /// The font family the theme asks for, if any. The app resolves it against
    /// the text system and falls back to the bundled Nerd Font.
    pub fn font_family(&self) -> Option<&str> {
        self.data.font_family.as_deref()
    }

    /// A theme-owned overlay colour at an explicit opacity.
    pub fn overlay_at(&self, alpha: u8) -> Rgba {
        with_alpha(self.data.palette.overlay, alpha)
    }

    /// The modal scrim: the window background at 80% opacity.
    pub fn overlay(&self) -> Rgba {
        self.overlay_at(0xcc)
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

/// Per-machine corner-radius override (logical pixels), or `None` to follow
/// the theme. Only the two radius metrics change; the rest of the theme's
/// metrics stay as declared.
static RADIUS_OVERRIDE: LazyLock<RwLock<Option<f32>>> = LazyLock::new(|| RwLock::new(None));

fn radius_override() -> Option<f32> {
    *RADIUS_OVERRIDE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Apply the user's override directly to both radius tokens. The setting is
/// deliberately not proportional: Dusk's declared 7 px / 12 px scale made
/// compact and dialog buttons differ even after the user chose one value.
fn apply_radius_override(data: &mut cob_theme::ThemeData) {
    apply_radius_metrics(data, radius_override());
}

fn apply_radius_metrics(data: &mut cob_theme::ThemeData, override_radius: Option<f32>) {
    let Some(radius) = override_radius else {
        return;
    };
    data.metrics.radius_sm = radius;
    data.metrics.radius_md = radius;
}

static ACTIVE: LazyLock<RwLock<ActiveTheme>> = LazyLock::new(|| {
    // Before `configure` runs there is no directory yet; the embedded default
    // example keeps the first frame paintable.
    let data = cob_theme::example_theme(cob_theme::DEFAULT_THEME)
        .expect("the default example theme must parse");
    RwLock::new(ActiveTheme {
        snapshot: Arc::new(ThemeSnapshot::new(data)),
    })
});

/// The loaded catalogue plus the last load's diagnostics.
struct Catalog {
    dir: PathBuf,
    /// Name, modification time and length of every `.toml` in `dir` at load
    /// time. Opening the settings page re-scans and reloads when this differs,
    /// without a file watcher or a new dependency.
    stamp: Vec<String>,
    themes: Arc<Vec<cob_theme::ThemeData>>,
    errors: Vec<cob_theme::ThemeError>,
    warnings: Vec<cob_theme::ThemeWarning>,
}

static CATALOG: LazyLock<RwLock<Catalog>> = LazyLock::new(|| {
    RwLock::new(Catalog {
        dir: PathBuf::new(),
        stamp: Vec::new(),
        themes: Arc::new(Vec::new()),
        errors: Vec::new(),
        warnings: Vec::new(),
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

/// Load every theme file in `dir`, then apply `id`.
///
/// A fresh directory is seeded with the example files first, so a user can
/// open the folder, copy a file and edit it. Seeding runs once (a marker in
/// the directory records it), which means a theme file the user deletes stays
/// deleted. If no readable theme is left at all, the examples are restored so
/// the app always starts with a palette.
pub fn configure(dir: &Path, id: &ThemeId) -> Arc<ThemeSnapshot> {
    seed_examples(dir);
    let mut loaded = cob_theme::load_dir(dir);
    if loaded.themes.is_empty() {
        log::warn!(
            "theme: no readable themes in {}; restoring the examples",
            dir.display()
        );
        if let Err(error) = cob_theme::restore_examples(dir) {
            log::warn!("theme: cannot restore examples: {error}");
        } else {
            loaded = cob_theme::load_dir(dir);
        }
    }
    // The default theme first, then by display name, so the dropdown does not
    // depend on file-system order and the fallback is the default theme.
    loaded.themes.sort_by(|a, b| {
        let rank = |theme: &cob_theme::ThemeData| theme.id.as_str() != cob_theme::DEFAULT_THEME;
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    {
        let mut catalog = catalog_write();
        catalog.dir = dir.to_path_buf();
        catalog.stamp = scan_stamp(dir);
        catalog.themes = Arc::new(loaded.themes);
        catalog.errors = loaded.errors;
        catalog.warnings = loaded.warnings;
    }
    set_theme_id(id)
}

/// Write the example theme files the first time the directory is configured.
/// Failures are logged, not fatal: an unwritable directory still uses the
/// embedded default until the user fixes it.
fn seed_examples(dir: &Path) {
    match cob_theme::ensure_examples(dir) {
        Ok(0) => {}
        Ok(count) => log::info!(
            "theme: wrote {count} example theme file(s) to {}",
            dir.display()
        ),
        Err(error) => log::warn!(
            "theme: cannot seed example themes in {}: {error}",
            dir.display()
        ),
    }
}

/// Reload only when a file in the theme directory was added, removed,
/// rewritten or resized since the last load.
///
/// This is the "open Settings" / "open the theme list" check from the theme
/// design: no watcher thread and no polling, just one directory scan when the
/// user can actually see the list. Returns the new snapshot when a reload
/// happened, `None` when nothing changed (so callers keep the current revision
/// and no cache is invalidated).
pub fn reload_if_changed(id: &ThemeId) -> Option<Arc<ThemeSnapshot>> {
    let (dir, stamp) = {
        let catalog = catalog_read();
        (catalog.dir.clone(), catalog.stamp.clone())
    };
    if dir.as_os_str().is_empty() || scan_stamp(&dir) == stamp {
        return None;
    }
    Some(configure(&dir, id))
}

/// A cheap fingerprint of a theme directory. File contents are not read: the
/// combination of name, modification time and length catches the edit a
/// theme author makes, and the cost is one `read_dir` over a handful of files.
fn scan_stamp(dir: &Path) -> Vec<String> {
    let mut stamp = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.ends_with(".toml") || name.starts_with('.') {
                continue;
            }
            let metadata = entry.metadata().ok();
            let modified = metadata
                .as_ref()
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0);
            let length = metadata
                .as_ref()
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            stamp.push(format!("{name}:{modified}:{length}"));
        }
    }
    stamp.sort();
    // Directory metadata catches a file added or removed on filesystems with
    // coarse file timestamps (FAT, some network shares).
    let dir_modified = std::fs::metadata(dir)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    stamp.push(format!("dir:{dir_modified}"));
    stamp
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
    let Some(mut data) = data else {
        return snapshot();
    };
    apply_radius_override(&mut data);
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

/// Store the per-machine corner-radius override and rebuild the active
/// snapshot so the next frame paints with it. `None` follows the theme again.
/// The theme id does not change: the catalogue keeps the declared metrics and
/// only the active snapshot is derived from them plus the override.
pub fn set_radius_override(base: Option<f32>) -> Arc<ThemeSnapshot> {
    *RADIUS_OVERRIDE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = base;
    let id = read().snapshot.data.id.clone();
    set_theme_id(&id)
}

/// The palette, metrics and syntax colours currently in effect. Callers that
/// paint should hold this rather than the process-wide accessors.
pub fn snapshot() -> Arc<ThemeSnapshot> {
    read().snapshot.clone()
}

/// Every theme file the settings page offers.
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
    /// Before `configure` runs the catalogue is empty: nothing to report, so
    /// the settings banner stays hidden instead of pointing at an empty path.
    #[test]
    fn diagnostics_are_empty_until_a_theme_directory_is_configured() {
        let (errors, warnings) = super::diagnostics();
        assert!(errors.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn a_theme_without_a_material_has_no_window_alpha() {
        let mut data = cob_theme::example_theme("cobdeck").expect("example theme");
        data.material = None;
        let theme = super::ThemeSnapshot::new(data);
        assert_eq!(theme.window_alpha(), None);
    }

    #[test]
    fn corner_radius_override_is_one_value_for_every_radius_token() {
        let mut data = cob_theme::example_theme("dusk").expect("example theme");
        assert_ne!(data.metrics.radius_sm, data.metrics.radius_md);

        super::apply_radius_metrics(&mut data, Some(9.0));

        assert_eq!(data.metrics.radius_sm, 9.0);
        assert_eq!(data.metrics.radius_md, 9.0);
    }

    /// The glass flag is the one part of a snapshot a window owns: deriving it
    /// must share the theme data and keep the identity caches key on, so a
    /// material change never looks like a theme change, and re-deriving with
    /// the same alpha must not allocate a new snapshot every frame.
    #[test]
    fn a_window_derives_its_own_glass_without_touching_the_theme_identity() {
        let data = cob_theme::example_theme("cobdeck").expect("example theme");
        let base = std::sync::Arc::new(super::ThemeSnapshot::new(data));
        assert_eq!(base.glass(), None);

        let glass = base.with_material(Some(0xae), false);
        assert_eq!(glass.glass(), Some(0xae));
        assert_eq!(glass.revision, base.revision);
        assert!(std::sync::Arc::ptr_eq(&glass.data, &base.data));
        assert!(
            std::sync::Arc::ptr_eq(&glass.with_material(Some(0xae), false), &glass),
            "the render path re-derives every frame; unchanged state must be free"
        );
        assert_ne!(
            glass.selection(),
            glass.with_material(Some(0xae), true).selection(),
            "an opaque plane strengthens the selection fill"
        );

        let solid = glass.with_material(None, false);
        assert_eq!(solid.glass(), None);
        assert_eq!(solid.revision, base.revision);
    }

    #[test]
    fn user_opacity_is_the_single_alpha_for_every_material_surface() {
        let data = cob_theme::example_theme("cobdeck").expect("example theme");
        let theme = super::ThemeSnapshot::new(data);
        let theme_alpha = theme.window_alpha().expect("CobDeck declares [material]");
        assert_eq!(
            theme.window_alpha_with(Some(0.5)),
            Some(128),
            "the slider value must reach chrome, panes and the editor unchanged"
        );
        assert!(128 < theme_alpha, "0.5 must be lighter than the theme");
        assert_eq!(
            theme.window_alpha_with(Some(1.0)),
            Some(255),
            "100% turns the material opaque"
        );
    }

    /// The directory fingerprint is what "open Settings → reload changed
    /// themes" compares. Editing a file must change it; reading it twice must
    /// not.
    #[test]
    fn the_directory_stamp_changes_when_a_theme_file_is_edited() {
        let dir = std::env::temp_dir().join(format!(
            "cobdeck-theme-stamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("aurora.toml");
        std::fs::write(&file, "schema = 1\n").unwrap();
        let first = super::scan_stamp(&dir);
        assert_eq!(first, super::scan_stamp(&dir), "a read must not move it");

        // Changing the length is enough even on a filesystem with coarse
        // timestamps.
        std::fs::write(&file, "schema = 1\n# edited\n").unwrap();
        let second = super::scan_stamp(&dir);
        assert_ne!(first, second);

        std::fs::remove_dir_all(&dir).unwrap();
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
