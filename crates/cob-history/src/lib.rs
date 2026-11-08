//! Shell command history and the menu that Tab completion opens.
//!
//! This crate is deliberately UI- and shell-free: it stores the commands the
//! user typed (most recent first), answers prefix queries for the terminal's
//! completion menu, and owns the selected row of that menu. The pane mirrors
//! the shell's input line; this crate never touches a PTY, a grid or GPUI.
//!
//! History is a small MRU list, not a log: recording a command that is already
//! present moves it to the front, blanks and control characters are refused,
//! and the list is capped so a long-lived profile cannot grow without bound.

/// How many commands one history keeps by default.
pub const DEFAULT_LIMIT: usize = 2_000;

/// How many candidates the completion menu shows at once.
pub const MAX_CANDIDATES: usize = 8;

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

/// The open completion menu: the candidates, the selected row and the line the
/// menu may restore when it is cancelled.
///
/// A menu opens in one of two ways. Tab selects the first row and inserts it
/// immediately. Typing only *shows* the list: no row is selected and the line
/// is untouched, so Enter still runs what the user typed instead of silently
/// replacing it with a longer history command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionState {
    candidates: Vec<String>,
    selected: Option<usize>,
    original: String,
    inserted: String,
}

impl CompletionState {
    /// Opened by Tab: the first match is inserted and selected.
    pub fn begin(candidates: Vec<String>, original: &str) -> Option<Self> {
        let inserted = candidates.first()?.clone();
        Some(Self {
            candidates,
            selected: Some(0),
            original: original.to_string(),
            inserted,
        })
    }

    /// Opened while typing: the list is shown, but nothing is selected and the
    /// line keeps exactly what the user typed.
    pub fn suggest(candidates: Vec<String>, original: &str) -> Option<Self> {
        candidates.first()?;
        Some(Self {
            candidates,
            selected: None,
            original: original.to_string(),
            inserted: original.to_string(),
        })
    }

    pub fn candidates(&self) -> &[String] {
        &self.candidates
    }

    /// The highlighted row, or `None` for a list that is only suggesting.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// The candidate currently shown on the input line (the typed line while
    /// nothing is selected).
    pub fn inserted(&self) -> &str {
        &self.inserted
    }

    /// The line the menu was opened on, restored on Escape.
    pub fn original(&self) -> &str {
        &self.original
    }

    /// Move the highlight and insert that row. From "nothing selected", Down
    /// starts at the first row and Up at the last.
    pub fn step(&mut self, up: bool) -> Option<&str> {
        let next = match self.selected {
            None if up => self.candidates.len().checked_sub(1)?,
            None => 0,
            Some(index) if up => index.checked_sub(1)?,
            Some(index) => (index + 1 < self.candidates.len()).then_some(index + 1)?,
        };
        self.selected = Some(next);
        self.inserted = self.candidates[next].clone();
        Some(&self.inserted)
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
/// entry (a history is scanned on every Tab press).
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
    fn matching_respects_the_menu_limit() {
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
    fn completion_starts_on_the_first_candidate_and_clamps() {
        let candidates = vec!["git status".to_string(), "git switch main".to_string()];
        let mut state = CompletionState::begin(candidates, "git s").unwrap();
        assert_eq!(state.inserted(), "git status");
        assert_eq!(state.selected(), Some(0));
        assert_eq!(state.original(), "git s");
        // Up at the first row is a no-op.
        assert_eq!(state.step(true), None);
        assert_eq!(state.step(false), Some("git switch main"));
        assert_eq!(state.selected(), Some(1));
        // Down at the last row is a no-op.
        assert_eq!(state.step(false), None);
        assert_eq!(state.step(true), Some("git status"));
    }

    #[test]
    fn a_suggestion_list_selects_nothing_until_navigated() {
        let candidates = vec!["git status".to_string(), "git switch main".to_string()];
        let mut state = CompletionState::suggest(candidates, "git s").unwrap();
        assert_eq!(state.selected(), None);
        assert_eq!(state.inserted(), "git s", "the typed line is untouched");
        // Down starts at the first row; Up from nothing starts at the last.
        assert_eq!(state.step(false), Some("git status"));
        assert_eq!(state.selected(), Some(0));
        let mut up =
            CompletionState::suggest(vec!["first".to_string(), "last".to_string()], "typed")
                .unwrap();
        assert_eq!(up.step(true), Some("last"));
        assert_eq!(up.selected(), Some(1));
    }

    #[test]
    fn a_menu_without_candidates_never_opens() {
        assert!(CompletionState::begin(Vec::new(), "git").is_none());
        assert!(CompletionState::suggest(Vec::new(), "git").is_none());
    }
}
