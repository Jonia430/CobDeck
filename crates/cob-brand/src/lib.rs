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

/// Log file written inside the per-user data directory.
pub const LOG_FILE: &str = "cobdeck.log";

/// Identifier and executable basename of the bundled scripted demo agent.
pub const DEMO_AGENT: &str = "cobdeck-demo";

/// Hidden directory skipped by the workspace file tree and content search.
pub const HIDDEN_DIR: &str = ".cobdeck";

/// Application version, taken from the workspace package version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_environment_names_share_the_prefix() {
        assert!(STATE_DIR_ENV.starts_with(ENV_PREFIX));
        assert!(AGENT_PATH_ENV.starts_with(ENV_PREFIX));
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
