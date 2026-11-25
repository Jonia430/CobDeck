//! Shell command history and the single command suggestion shown at the prompt.
//!
//! This crate is deliberately UI- and shell-free: it stores the commands the
//! user typed (most recent first), answers prefix queries for the terminal's
//! command suggestion, and keeps the reminder tied to the line it was built
//! from. The pane mirrors the shell's input line; this crate never touches a
//! PTY, a grid or GPUI.
//!
//! History is a small MRU list, not a log: recording a command that is already
//! present moves it to the front, blanks and control characters are refused,
//! and the list is capped so a long-lived profile cannot grow without bound.

/// How many commands one history keeps by default.
pub const DEFAULT_LIMIT: usize = 2_000;

/// Longest command kept; a pasted multi-megabyte line is not a command.
const MAX_COMMAND_CHARS: usize = 4_000;

/// A most-recent-first list of shell commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandHistory {
    entries: Vec<String>,
    limit: usize,
}

impl Default for CommandHistory {
    fn default() -> Self {
        Self::new(DEFAULT_LIMIT)
    }
}

impl CommandHistory {
    pub fn new(limit: usize) -> Self {
        Self {
            entries: Vec::new(),
            limit: limit.max(1),
        }
    }

    /// Build from persisted entries, keeping their order (most recent first).
    pub fn from_entries(entries: impl IntoIterator<Item = String>, limit: usize) -> Self {
        let mut history = Self::new(limit);
        for entry in entries {
            history.push_unique(&entry);
        }
        history
    }

    /// Most recent first.
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Record a command that is about to run. Returns `false` when the command
    /// is blank, contains a control character, or is already the newest entry
    /// (nothing changed, so no write is needed).
    pub fn record(&mut self, command: &str) -> bool {
        let Some(command) = clean(command) else {
            return false;
        };
        if self
            .entries
            .first()
            .is_some_and(|newest| newest == &command)
        {
            return false;
        }
        self.entries.retain(|entry| entry != &command);
        self.entries.insert(0, command);
        self.entries.truncate(self.limit);
        true
    }

    /// Append entries another window recorded, newest-last, without dropping
    /// this history's own order. Used when a shared history file is merged
    /// before a write.
    pub fn merge_older(&mut self, entries: impl IntoIterator<Item = String>) {
        for entry in entries {
            self.push_unique(&entry);
        }
        self.entries.truncate(self.limit);
    }

    /// Commands starting with `prefix`, most recent first. The comparison is
    /// case-insensitive because shells on Windows treat commands that way, and
    /// an entry identical to the typed line is skipped: completing it would be
    /// a no-op.
    pub fn matches(&self, prefix: &str, limit: usize) -> Vec<String> {
        let needle = prefix.trim();
        if needle.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for entry in &self.entries {
            if entry == needle {
                continue;
            }
            if starts_with_ignore_case(entry, needle) {
                matches.push(entry.clone());
                if matches.len() >= limit {
                    break;
                }
            }
        }
        matches
    }

    fn push_unique(&mut self, entry: &str) {
        let Some(entry) = clean(entry) else {
            return;
        };
        if self.entries.len() >= self.limit {
            return;
        }
        if !self.entries.iter().any(|existing| existing == &entry) {
            self.entries.push(entry);
        }
    }
}

/// One history command suggested for the line currently being typed.
///
/// The suggestion is passive: showing it does not alter the shell's line, and
/// Right is the only key that accepts it. Keeping `original` lets the pane
/// refuse a stale suggestion if the shell line changed after the hint appeared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSuggestion {
    original: String,
    command: String,
}

impl CommandSuggestion {
    pub fn new(command: String, original: &str) -> Option<Self> {
        if command.is_empty() || command == original {
            return None;
        }
        Some(Self {
            original: original.to_string(),
            command,
        })
    }

    /// The command Right accepts.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The part of the command not already present on the input line.
    pub fn suffix(&self) -> &str {
        let chars = self.original.chars().count();
        let byte = self
            .command
            .char_indices()
            .nth(chars)
            .map_or(self.command.len(), |(byte, _)| byte);
        &self.command[byte..]
    }

    /// The input line this suggestion was built from.
    pub fn original(&self) -> &str {
        &self.original
    }
}

/// Reject blanks, control characters (a multi-line paste is not one command)
/// and oversized text. The command is trimmed so matching ignores indentation
/// the shell would discard anyway.
fn clean(command: &str) -> Option<String> {
    let command = command.trim();
    if command.is_empty() || command.chars().count() > MAX_COMMAND_CHARS {
        return None;
    }
    if command.chars().any(char::is_control) {
        return None;
    }
    Some(command.to_string())
}

/// Case-insensitive `starts_with` without allocating a lowercased copy per
/// entry (a history is scanned as the prompt prefix changes).
fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    let mut text = text.chars().flat_map(char::to_lowercase);
    for expected in prefix.chars().flat_map(char::to_lowercase) {
        match text.next() {
            Some(actual) if actual == expected => {}
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(entries: &[&str]) -> CommandHistory {
        let mut history = CommandHistory::new(10);
        for entry in entries {
            history.record(entry);
        }
        history
    }

    #[test]
    fn recording_moves_a_repeated_command_to_the_front() {
        let mut history = history(&["git status", "cargo test", "git status"]);
        assert_eq!(history.entries(), ["git status", "cargo test"]);
        assert!(!history.record("git status"), "already the newest entry");
        assert!(history.record("ls"));
        assert_eq!(history.entries(), ["ls", "git status", "cargo test"]);
    }

    #[test]
    fn history_is_capped_and_old_entries_fall_off() {
        let mut history = CommandHistory::new(3);
        for command in ["one", "two", "three", "four"] {
            history.record(command);
        }
        assert_eq!(history.entries(), ["four", "three", "two"]);
    }

    #[test]
    fn blanks_and_multiline_pastes_are_not_commands() {
        let mut history = CommandHistory::new(10);
        assert!(!history.record("   "));
        assert!(!history.record("a\r\nb"));
        assert!(!history.record("one\ntwo"));
        assert!(history.entries().is_empty());
        // Surrounding whitespace is trimmed, not rejected.
        assert!(history.record("  cargo test  "));
        assert_eq!(history.entries(), ["cargo test"]);
    }

    #[test]
    fn matching_is_case_insensitive_and_most_recent_first() {
        let history = history(&[
            "git commit -m x",
            "cargo test",
            "Git status",
            "git commit --amend",
        ]);
        assert_eq!(
            history.matches("git", 8),
            ["git commit --amend", "Git status", "git commit -m x"]
        );
        assert_eq!(history.matches("GIT commit", 8).len(), 2);
        // An exact match has nothing left to complete.
        assert!(history.matches("cargo test", 8).is_empty());
        assert!(history.matches("", 8).is_empty());
        assert!(history.matches("  ", 8).is_empty());
    }

    #[test]
    fn matching_respects_the_limit() {
        let history = history(&["a1", "a2", "a3", "a4"]);
        assert_eq!(history.matches("a", 2), ["a4", "a3"]);
        assert_eq!(history.matches("a", 0), Vec::<String>::new());
    }

    #[test]
    fn merging_keeps_this_history_order_and_appends_the_rest() {
        // The helper records oldest first, so this history is `old`, `new`.
        let mut history = history(&["new", "old"]);
        history.merge_older(vec![
            "old".to_string(),
            "elsewhere".to_string(),
            "new".to_string(),
        ]);
        assert_eq!(history.entries(), ["old", "new", "elsewhere"]);
    }

    #[test]
    fn a_suggestion_keeps_the_line_it_was_built_from() {
        let suggestion = CommandSuggestion::new("git status".to_string(), "git s").unwrap();
        assert_eq!(suggestion.command(), "git status");
        assert_eq!(suggestion.suffix(), "tatus");
        assert_eq!(suggestion.original(), "git s");
        let different_case = CommandSuggestion::new("GIT status".to_string(), "git s").unwrap();
        assert_eq!(different_case.suffix(), "tatus");
        assert!(CommandSuggestion::new(String::new(), "git s").is_none());
        assert!(CommandSuggestion::new("git s".to_string(), "git s").is_none());
    }
}
