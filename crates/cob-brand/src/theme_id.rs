use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Prefix that older settings and `extends` values used in front of a file
/// stem. Ids are bare stems now; the prefix is still accepted when reading.
const LEGACY_FILE_PREFIX: &str = "file:";

/// The theme a fresh install starts with.
pub const DEFAULT_THEME: &str = "dusk";

/// The durable identity of a theme: the stem of its `.toml` file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThemeId(String);

impl ThemeId {
    /// An id from a theme file stem (`"cobdeck"`, `"aurora"`).
    pub fn parse(raw: &str) -> Self {
        let stem = raw.strip_prefix(LEGACY_FILE_PREFIX).unwrap_or(raw);
        Self(stem.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ThemeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Default for ThemeId {
    fn default() -> Self {
        Self::parse(DEFAULT_THEME)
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
        // short early name) for the default theme.
        if raw == super::LEGACY_SLUG || raw == "hive" {
            return Ok(Self::default());
        }
        // An unknown key is preserved: the user may restore the theme file
        // later, and the loader falls back to the first theme until then.
        Ok(Self::parse(&raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Older settings stored `"file:<stem>"`; ids are bare stems now and both
    /// forms point at the same file. An unknown id is preserved so restoring
    /// the file re-applies it.
    #[test]
    fn legacy_theme_ids_migrate_to_file_stems() {
        let legacy: ThemeId =
            serde_json::from_str("\"file:aurora\"").expect("theme id deserializes");
        assert_eq!(legacy, ThemeId::parse("aurora"));
        let hive: ThemeId = serde_json::from_str("\"hive\"").expect("theme id deserializes");
        assert_eq!(hive, ThemeId::default());
        let unknown: ThemeId =
            serde_json::from_str("\"some-future-theme\"").expect("theme id deserializes");
        assert_eq!(unknown.as_str(), "some-future-theme");
    }

    #[test]
    fn theme_id_roundtrips() {
        assert_eq!(ThemeId::parse("tokyo-night").as_str(), "tokyo-night");
        assert_eq!(ThemeId::parse("file:aurora").as_str(), "aurora");
        assert_eq!(ThemeId::default().as_str(), DEFAULT_THEME);
        assert_eq!(DEFAULT_THEME, "dusk");
    }
}
