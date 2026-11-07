//! Built-in color themes and the process-wide active palette.
//!
//! The theme data itself lives in `cob-theme` (display data, no `gpui`); this
//! module is the render-side adapter: it keeps the active palette for the
//! process and turns RGB values into GPUI colours. Every painted colour in the
//! application goes through the accessors below, so a theme switch repaints
//! the whole shell — panels, editor, dialogs and the terminal ANSI palette —
//! without restarting anything.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use cob_term::Palette as TerminalPalette;
use gpui::Rgba;

pub use cob_theme::{Scheme, ThemeId, UiPalette, mix};

struct ActiveTheme {
    ui: UiPalette,
    terminal: TerminalPalette,
}

fn active_from(palette: UiPalette) -> ActiveTheme {
    ActiveTheme {
        terminal: palette.terminal.clone(),
        ui: palette,
    }
}

static ACTIVE: LazyLock<RwLock<ActiveTheme>> = LazyLock::new(|| {
    let mut themes = cob_theme::builtins().themes;
    let palette = themes
        .drain(..)
        .next()
        .expect("the built-in theme catalogue cannot be empty")
        .palette;
    RwLock::new(active_from(palette))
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
pub fn configure(dir: &Path, id: &ThemeId) {
    let loaded = cob_theme::load_all(dir);
    {
        let mut catalog = catalog_write();
        catalog.dir = dir.to_path_buf();
        catalog.themes = Arc::new(loaded.themes);
        catalog.errors = loaded.errors;
        catalog.warnings = loaded.warnings;
    }
    set_theme_id(id);
}

/// Re-scan the configured theme directory and re-apply `id`.
pub fn reload(id: &ThemeId) {
    let dir = catalog_read().dir.clone();
    if dir.as_os_str().is_empty() {
        set_theme_id(id);
        return;
    }
    configure(&dir, id);
}

/// Apply a theme by id. An unknown id keeps the default palette and leaves the
/// stored key alone, so restoring the theme file makes it active on reload.
pub fn set_theme_id(id: &ThemeId) {
    let catalog = catalog_read();
    let palette = catalog
        .themes
        .iter()
        .find(|theme| &theme.id == id)
        .or_else(|| catalog.themes.first())
        .map(|theme| theme.palette.clone());
    drop(catalog);
    if let Some(palette) = palette {
        *ACTIVE
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = active_from(palette);
    }
}

/// Every theme the settings page can offer, built-in and user-defined.
pub fn catalog() -> Arc<Vec<cob_theme::ThemeData>> {
    catalog_read().themes.clone()
}

pub fn data(id: &ThemeId) -> Option<cob_theme::ThemeData> {
    catalog_read()
        .themes
        .iter()
        .find(|theme| &theme.id == id)
        .cloned()
}

pub fn display_name(id: &ThemeId) -> String {
    data(id)
        .map(|theme| theme.name)
        .unwrap_or_else(|| id.as_str().to_string())
}

/// `(errors, warnings)` from the last load, for the settings banner.
pub fn problems() -> (usize, usize) {
    let catalog = catalog_read();
    (catalog.errors.len(), catalog.warnings.len())
}

pub fn terminal_palette() -> TerminalPalette {
    read().terminal.clone()
}

/// The modal scrim: the window background at 80% opacity.
pub fn overlay() -> Rgba {
    with_alpha(read().ui.overlay, 0xcc)
}

/// Translucent window background used by the "process exited" badge.
pub fn bg_overlay() -> Rgba {
    with_alpha(read().ui.bg, 0xe0)
}

macro_rules! accessors {
    ($($name:ident),* $(,)?) => {
        $(
            pub fn $name() -> u32 {
                read().ui.$name
            }
        )*
    };
}

accessors!(
    bg,
    panel,
    panel_alt,
    editor_bg,
    input_bg,
    hover,
    hover_strong,
    selected,
    selection_bg,
    tab_active_bg,
    tab_inactive_bg,
    border,
    border_soft,
    border_strong,
    separator,
    text,
    text_secondary,
    muted,
    faint,
    dim,
    disabled,
    accent,
    accent_hover,
    accent_bg,
    accent_bg_dim,
    accent_border,
    accent_border_strong,
    danger,
    danger_text,
    danger_bg,
    danger_border,
    warn,
    warn_bg,
    success_text,
    diff_added_bg,
    diff_removed_bg,
    diff_added_highlight_bg,
    diff_removed_highlight_bg,
    info,
);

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
