//! Gitignore-style filtering for remote search results.
//!
//! Remote content and file-name searches run `grep`/`find` on the server. The
//! server has no portable way to evaluate `.gitignore`, so the desktop layer
//! reads the workspace's ignore files over SFTP and filters the parsed hits
//! with the same `ignore` crate rules the local walker uses.

use std::collections::BTreeSet;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// Ignore files collected from one remote workspace, keyed by their directory.
#[derive(Clone, Debug, Default)]
pub struct IgnoreRules {
    files: Vec<RuleFile>,
    /// Plain directory names from workspace-root ignore files that can be
    /// pushed into the remote `grep --exclude-dir` / `find -prune` command so
    /// ignored trees are not scanned at all.
    dir_excludes: BTreeSet<String>,
    /// Plain names that a root negation re-includes. They stay out of
    /// [`Self::dir_exclude_names`] so the server still visits them and the
    /// client-side matcher decides.
    dir_reincluded: BTreeSet<String>,
}

#[derive(Clone, Debug)]
struct RuleFile {
    /// Workspace-relative directory the rules apply to (empty = workspace root).
    dir: String,
    /// Insertion order; a later file in the same directory wins.
    order: usize,
    matcher: Gitignore,
}

impl IgnoreRules {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Add one `.gitignore`, `.ignore` or `.git/info/exclude` file.
    ///
    /// `path` is workspace-relative with `/` separators and `contents` is the
    /// file text. Returns whether a matcher was added: files inside an already
    /// ignored directory are skipped, matching git's "do not descend" rule.
    pub fn add_file(&mut self, path: &str, contents: &str) -> bool {
        let path = path.trim_start_matches("./");
        let (dir, is_vcs_exclude) = if path == ".git/info/exclude" {
            (String::new(), true)
        } else {
            let Some((dir, name)) = split_dir_name(path) else {
                return false;
            };
            if name != ".gitignore" && name != ".ignore" {
                return false;
            }
            (dir.to_string(), false)
        };
        if !is_vcs_exclude && !dir.is_empty() && self.is_ignored(&dir, true) {
            return false;
        }
        let root_rules = dir.is_empty();
        let mut builder = GitignoreBuilder::new(".");
        for (index, raw_line) in contents.lines().enumerate() {
            let line = if index == 0 {
                raw_line.trim_start_matches('\u{feff}')
            } else {
                raw_line
            };
            if root_rules {
                let trimmed = line.trim();
                let (negated, pattern) = match trimmed.strip_prefix('!') {
                    Some(rest) => (true, rest),
                    None => (false, trimmed),
                };
                if let Some(name) = simple_directory_name(pattern) {
                    if negated {
                        self.dir_reincluded.insert(name);
                    } else {
                        self.dir_excludes.insert(name);
                    }
                }
            }
            let _ = builder.add_line(None, line);
        }
        let Ok(matcher) = builder.build() else {
            return false;
        };
        if matcher.is_empty() {
            return false;
        }
        let order = self.files.len();
        self.files.push(RuleFile {
            dir,
            order,
            matcher,
        });
        true
    }

    /// Plain directory names that root ignore files exclude and no root
    /// negation re-includes. Only basename patterns without wildcards or a
    /// path separator qualify, so translating them to a recursive
    /// `--exclude-dir` cannot exclude a path the rules actually keep. Nested
    /// ignore files are deliberately not used here because a basename exclude
    /// would apply outside their directory.
    pub fn dir_exclude_names(&self) -> Vec<String> {
        self.dir_excludes
            .difference(&self.dir_reincluded)
            .cloned()
            .collect()
    }

    /// Whether a workspace-relative path is ignored. Parent directories are
    /// checked first so a pattern such as `build/` hides everything below it,
    /// including paths a nested `.gitignore` tries to re-include.
    pub fn is_ignored(&self, path: &str, is_dir: bool) -> bool {
        if self.files.is_empty() {
            return false;
        }
        let path = path.trim_start_matches("./").trim_end_matches('/');
        if path.is_empty() {
            return false;
        }
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if parts.is_empty() {
            return false;
        }
        for depth in 1..=parts.len() {
            let target = parts[..depth].join("/");
            let target_is_dir = depth < parts.len() || is_dir;
            if self.match_target(&target, target_is_dir) == Some(true) {
                return true;
            }
        }
        false
    }

    /// Evaluate applicable rule files for `target`. The deepest directory's
    /// rules win over parent rules; within one directory, the last-added file
    /// wins (`.ignore` over `.gitignore` over `.git/info/exclude`).
    fn match_target(&self, target: &str, is_dir: bool) -> Option<bool> {
        let mut applicable: Vec<&RuleFile> = self
            .files
            .iter()
            .filter(|rule| {
                rule.dir.is_empty()
                    || target
                        .strip_prefix(&rule.dir)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .collect();
        applicable.sort_by(|left, right| {
            let left_depth = directory_depth(&left.dir);
            let right_depth = directory_depth(&right.dir);
            right_depth
                .cmp(&left_depth)
                .then_with(|| right.order.cmp(&left.order))
        });
        for rule in applicable {
            let relative = if rule.dir.is_empty() {
                target
            } else {
                target
                    .strip_prefix(&rule.dir)
                    .unwrap_or(target)
                    .trim_start_matches('/')
            };
            if relative.is_empty() {
                continue;
            }
            let matched = rule.matcher.matched(relative, is_dir);
            if matched.is_ignore() {
                return Some(true);
            }
            if matched.is_whitelist() {
                return Some(false);
            }
        }
        None
    }
}

/// A basename-only directory pattern that is safe to translate into a
/// recursive `--exclude-dir=<name>` / `find -type d -name <name> -prune`.
/// Anchored, path-shaped, wildcard, escaped and negated forms are skipped;
/// the client-side matcher still filters their hits.
fn simple_directory_name(pattern: &str) -> Option<String> {
    let pattern = pattern.trim();
    if pattern.is_empty()
        || pattern.starts_with('#')
        || pattern.starts_with('/')
        || pattern.contains('\\')
    {
        return None;
    }
    let name = pattern.strip_suffix('/').unwrap_or(pattern);
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name
            .chars()
            .any(|ch| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}' | '!'))
    {
        return None;
    }
    Some(name.to_string())
}

fn split_dir_name(path: &str) -> Option<(&str, &str)> {
    if path.is_empty() {
        return None;
    }
    match path.rsplit_once('/') {
        Some((dir, name)) => Some((dir, name)),
        None => Some(("", path)),
    }
}

fn directory_depth(dir: &str) -> usize {
    if dir.is_empty() {
        0
    } else {
        dir.split('/').count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(files: &[(&str, &str)]) -> IgnoreRules {
        let mut rules = IgnoreRules::new();
        for (path, contents) in files {
            rules.add_file(path, contents);
        }
        rules
    }

    #[test]
    fn root_gitignore_matches_files_negation_and_directories() {
        let rules = rules(&[(".gitignore", "*.log\n!keep.log\nbuild/\n")]);
        assert!(rules.is_ignored("debug.log", false));
        assert!(!rules.is_ignored("keep.log", false));
        assert!(rules.is_ignored("build/out.txt", false));
        assert!(rules.is_ignored("src/build/out.txt", false));
        assert!(!rules.is_ignored("src/main.rs", false));
    }

    #[test]
    fn nested_gitignore_overrides_parent_rules() {
        let rules = rules(&[
            (".gitignore", "*.tmp\n"),
            ("sub/.gitignore", "!keep.tmp\nlocal.txt\n"),
        ]);
        assert!(!rules.is_ignored("sub/keep.tmp", false));
        assert!(rules.is_ignored("other/keep.tmp", false));
        assert!(rules.is_ignored("sub/local.txt", false));
        assert!(!rules.is_ignored("local.txt", false));
    }

    #[test]
    fn ignored_directory_cannot_reinclude_children() {
        let rules = rules(&[
            (".gitignore", "secret/\n"),
            ("secret/.gitignore", "!notes.txt\n"),
        ]);
        assert!(rules.is_ignored("secret/notes.txt", false));
    }

    #[test]
    fn ignore_file_wins_over_gitignore_and_vcs_exclude() {
        let rules = rules(&[
            (".git/info/exclude", "*.log\n"),
            (".gitignore", "*.log\n!keep.log\n"),
            (".ignore", "!important.log\n"),
        ]);
        assert!(!rules.is_ignored("keep.log", false));
        assert!(!rules.is_ignored("important.log", false));
        assert!(rules.is_ignored("debug.log", false));
    }

    #[test]
    fn dot_ignore_is_preferred_same_directory() {
        // Same directory, later-added `.ignore` must win over `.gitignore`.
        let rules = rules(&[(".gitignore", "*.log\n"), (".ignore", "!keep.log\n")]);
        assert!(!rules.is_ignored("keep.log", false));
    }

    #[test]
    fn root_dir_excludes_collect_only_safe_plain_names() {
        let collected = rules(&[
            (
                ".gitignore",
                "# comment\ndist/\nlogs\n*.tmp\nsub/nested\n/anchored\nvendor\\ dir\n",
            ),
            (".git/info/exclude", "cache/\n!logs/\n"),
        ]);
        let names = collected.dir_exclude_names();
        assert_eq!(names, vec!["cache".to_string(), "dist".to_string()]);

        // Nested ignore files are client-filtered only: a basename exclude
        // would apply outside their directory.
        let nested = rules(&[
            (".gitignore", "dist/\n"),
            ("sub/.gitignore", "vendor/\n!dist/\n"),
        ]);
        assert_eq!(nested.dir_exclude_names(), vec!["dist".to_string()]);
    }
}
