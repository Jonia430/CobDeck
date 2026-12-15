//! The one place that knows what this product is called.
//!
//! Everything user-visible or otherwise tied to the product identity — window
//! titles, the About panel, per-user state directories, log files, environment
//! variables passed to child shells, temporary-file prefixes and the bundled
//! demo agent — derives from the constants below. Renaming the product again
//! only needs edits here plus the packaging metadata (`Cargo.toml`, icons).
//!
//! Code that needs a lowercase or concatenated form should build it from
//! [`SLUG`] at runtime instead of spelling the name out again.

mod theme_id;
pub mod time;

pub use theme_id::{DEFAULT_THEME, ThemeId};

/// Human-facing product name, used in window titles and UI copy.
pub const NAME: &str = "CobDeck";

/// Machine-friendly product name: executable basename, on-disk directory, log
/// file stem and temporary-file prefix.
pub const SLUG: &str = "cobdeck";

/// Slug used by releases before the CobDeck rename. Kept only so existing
/// installations can be migrated; new code must never write to it.
pub const LEGACY_SLUG: &str = "hive-deck";

/// Environment variable that tells a child shell where the app's state lives.
pub const STATE_DIR_ENV: &str = "COBDECK_STATE_DIR";

/// Prefix reserved for environment variables owned by the application.
/// Child processes must not inherit user-supplied variables under this prefix.
pub const ENV_PREFIX: &str = "COBDECK_";

/// Extra executable search path read by agent discovery.
pub const AGENT_PATH_ENV: &str = "COBDECK_AGENT_PATH";

/// Overrides the directory containing hot-reloadable agent screen manifests.
pub const AGENT_DETECTION_DIR_ENV: &str = "COBDECK_AGENT_DETECTION_DIR";

/// Log file written inside the per-user data directory.
pub const LOG_FILE: &str = "cobdeck.log";

/// Environment variable that enables the per-frame budget counters in a
/// release build. Set by the developer, never by the application.
pub const FRAME_BUDGET_ENV: &str = "COBDECK_FRAME_BUDGET";

/// Environment variable that makes a release build log one `frame trace:` line
/// per painted frame, so a burst of repaints can be told apart from one slow
/// frame. Companion to [`FRAME_BUDGET_ENV`], which only reports averages.
pub const FRAME_TRACE_ENV: &str = "COBDECK_FRAME_TRACE";

/// Developer diagnostic that opens a compact window regardless of the saved
/// size. It makes the window-size effect on a software-rendered full-window
/// redraw measurable without editing or deleting saved settings.
pub const COMPACT_WINDOW_ENV: &str = "COBDECK_COMPACT_WINDOW";

/// Environment variable that overrides the user theme directory. Used by
/// automation and screenshot runs; the application never sets it.
pub const THEME_DIR_ENV: &str = "COBDECK_THEME_DIR";

/// Environment variable that forces reduced motion regardless of the theme or
/// the operating-system setting. Set by the developer or the user.
pub const REDUCE_MOTION_ENV: &str = "COBDECK_REDUCE_MOTION";

/// Environment variable that forces the software-renderer policy even when a
/// hardware adapter is available. The policy otherwise follows GPUI's selected
/// renderer and its DXGI software-adapter flag, so this is the only way to
/// exercise the low-power frame cadence and the software probe intervals on a
/// normal workstation. It does not change the window material: the backdrop is
/// composited by the platform, not by the renderer. Set by the developer, never
/// by the app.
pub const SOFTWARE_RENDER_ENV: &str = "COBDECK_FORCE_SOFTWARE";

/// Marker line that separates the file-name list from content matches in
/// remote search output.
pub const FILE_SEARCH_MARKER: &str = "__COBDECK_FILE_SEARCH__";

/// Suffix appended to a product slug to derive the DPAPI entropy that binds a
/// secret blob to this application's SSH credential store.
pub const SECRET_ENTROPY_SUFFIX: &str = ".ssh.v1";

/// Identifier and executable basename of the bundled scripted demo agent.
pub const DEMO_AGENT: &str = "cobdeck-demo";

/// Hidden directory skipped by the workspace file tree and content search.
pub const HIDDEN_DIR: &str = ".cobdeck";

/// Application version, taken from the workspace package version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// DPAPI entropy that binds a secret blob to `slug`'s SSH credential store.
///
/// Building the label here instead of inside the secret crate keeps the
/// product identity in one place: a future rename only edits the constants
/// above.
pub fn secret_entropy_for(slug: &str) -> Vec<u8> {
    format!("{slug}{SECRET_ENTROPY_SUFFIX}").into_bytes()
}

/// DPAPI entropy for the current product slug.
pub fn secret_entropy() -> Vec<u8> {
    secret_entropy_for(SLUG)
}

/// DPAPI entropy used by the pre-rename product. Existing blobs were bound to
/// it, so decryption keeps a fallback; new blobs always use
/// [`secret_entropy`].
pub fn legacy_secret_entropy() -> Vec<u8> {
    secret_entropy_for(LEGACY_SLUG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_environment_names_share_the_prefix() {
        assert!(STATE_DIR_ENV.starts_with(ENV_PREFIX));
        assert!(AGENT_PATH_ENV.starts_with(ENV_PREFIX));
        assert!(AGENT_DETECTION_DIR_ENV.starts_with(ENV_PREFIX));
        assert!(FRAME_BUDGET_ENV.starts_with(ENV_PREFIX));
        assert!(FRAME_TRACE_ENV.starts_with(ENV_PREFIX));
        assert!(THEME_DIR_ENV.starts_with(ENV_PREFIX));
        assert!(REDUCE_MOTION_ENV.starts_with(ENV_PREFIX));
        assert!(SOFTWARE_RENDER_ENV.starts_with(ENV_PREFIX));
    }

    #[test]
    fn remote_search_marker_is_product_specific() {
        assert!(FILE_SEARCH_MARKER.starts_with("__"));
        assert!(FILE_SEARCH_MARKER.ends_with("__"));
        assert!(FILE_SEARCH_MARKER.contains(&SLUG.to_ascii_uppercase()));
    }

    #[test]
    fn secret_entropy_is_derived_from_the_slugs() {
        assert_eq!(
            secret_entropy(),
            format!("{SLUG}{SECRET_ENTROPY_SUFFIX}").into_bytes()
        );
        assert_eq!(
            legacy_secret_entropy(),
            format!("{LEGACY_SLUG}{SECRET_ENTROPY_SUFFIX}").into_bytes()
        );
        assert_ne!(secret_entropy(), legacy_secret_entropy());
    }

    #[test]
    fn derived_names_track_the_slug() {
        assert_eq!(SLUG, SLUG.to_ascii_lowercase());
        assert_eq!(DEMO_AGENT, format!("{SLUG}-demo"));
        assert_eq!(LOG_FILE, format!("{SLUG}.log"));
        assert_eq!(HIDDEN_DIR, format!(".{SLUG}"));
    }

    #[test]
    fn display_name_is_not_empty() {
        assert!(!NAME.trim().is_empty());
        assert_eq!(NAME.to_ascii_lowercase(), SLUG);
    }
}
