//! Search planning for the two backends: the local walker and remote grep.
//!
//! The same [`SearchOptions`] compile into walker settings (used by
//! [`crate::search`]) and a remote grep command (used over SSH). Remote output
//! is parsed here as well, so the SEARCH panel and the command palette cannot
//! disagree about what a grep line means.

use crate::SearchOptions;
use cob_fs::fuzzy_file_score;

/// Separates the file-name list from the content matches in remote output.
pub const MARKER: &str = "__COBDECK_FILE_SEARCH__";
/// Names the remote `find` pipeline may emit before it is cut off.
const NAME_LINE_LIMIT: usize = 1500;
/// Directories both backends skip. Kept here so local and remote agree.
const REMOTE_EXCLUDE_RE: &str =
    "(^|/)(\\.git|node_modules|target|dist|build|\\.next|\\.venv|venv|__pycache__)(/|$)";
const REMOTE_EXCLUDE_DIRS: &str = "--exclude-dir=.git --exclude-dir=node_modules --exclude-dir=target \
     --exclude-dir=dist --exclude-dir=build --exclude-dir=.next --exclude-dir=.venv \
     --exclude-dir=venv --exclude-dir=__pycache__";

/// What the remote command should return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMode {
    /// File names plus `grep -n` matches (the SEARCH panel).
    Matches { limit: usize },
    /// `grep -n` matches only (the command palette).
    Content { limit: usize },
    /// Matching file paths only (`grep -l`, used by remote Replace All).
    Files { limit: usize },
}

/// One compiled search request. The local backend uses [`Self::options`];
/// the remote backend uses [`Self::remote_command`] and [`Self::parse_remote`].
#[derive(Clone, Debug)]
pub struct SearchPlan {
    options: SearchOptions,
    mode: SearchMode,
}

impl SearchPlan {
    pub fn new(options: SearchOptions, mode: SearchMode) -> Self {
        Self { options, mode }
    }

    pub fn options(&self) -> &SearchOptions {
        &self.options
    }

    pub fn mode(&self) -> SearchMode {
        self.mode
    }

    /// POSIX shell command for `root`. `quote` is the app's single quoting
    /// rule (`cob_session::posix_quote`).
    pub fn remote_command(
        &self,
        root: &str,
        query: &str,
        quote: impl Fn(&str) -> String,
    ) -> String {
        let grep = self.grep_command(query, &quote);
        match self.mode {
            SearchMode::Matches { .. } => format!(
                "cd {} || exit 1; find . -type f 2>/dev/null | grep -vE {} | head -{NAME_LINE_LIMIT}; printf '\\n{MARKER}\\n'; {grep}",
                quote(root),
                quote(REMOTE_EXCLUDE_RE),
            ),
            SearchMode::Content { .. } | SearchMode::Files { .. } => {
                format!("cd {} || exit 1; {grep}", quote(root))
            }
        }
    }

    fn grep_command(&self, query: &str, quote: &impl Fn(&str) -> String) -> String {
        let options = &self.options;
        // `-r` (not `-R`): symlinks inside the tree must not be followed, or a
        // link can expose files outside the remote workspace root.
        let mut flags = vec!["-r", "-I"];
        match self.mode {
            SearchMode::Files { .. } => flags.push("-l"),
            SearchMode::Matches { .. } | SearchMode::Content { .. } => flags.push("-n"),
        }
        // Smart case is applied here, not left to the caller: a query with an
        // uppercase character is case-sensitive on both backends.
        if !options.effective_case_sensitive(query) {
            flags.push("-i");
        }
        if options.whole_word {
            flags.push("-w");
        }
        flags.push(if options.regex { "-E" } else { "-F" });
        flags.push("--binary-files=without-match");

        let include = glob_flags(&options.include, "--include", quote);
        let exclude = glob_flags(&options.exclude, "--exclude", quote);
        // The local walker hides dotfiles unless asked; mirror that with a
        // basename exclude. `--exclude-dir` already drops `.git`.
        let hidden = if options.hidden {
            String::new()
        } else {
            format!(" --exclude={}", quote(".*"))
        };
        let limit = match self.mode {
            SearchMode::Matches { limit }
            | SearchMode::Content { limit }
            | SearchMode::Files { limit } => limit,
        };
        format!(
            "grep {} {} {}{hidden} {REMOTE_EXCLUDE_DIRS} -e {} . 2>/dev/null | head -{limit}",
            flags.join(" "),
            include,
            exclude,
            quote(query),
        )
    }

    /// Parse the combined `find` + `grep` output. `None` means the remote
    /// shell failed before printing the marker.
    pub fn parse_remote(
        &self,
        output: &str,
        query: &str,
        caps: ParseCaps,
    ) -> Option<RemoteSearchOutput> {
        let (names_text, content_text) = output.split_once(MARKER)?;
        let names: Vec<&str> = names_text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let contents: Vec<&str> = content_text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();

        let mut ranked = Vec::new();
        for line in names.iter().take(caps.name_lines) {
            let Some(path) = line.strip_prefix("./") else {
                continue;
            };
            if path_is_hidden(path) {
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or(path);
            if let Some(score) = fuzzy_file_score(query, name, path) {
                ranked.push((score, path.to_string(), name.to_string()));
            }
        }
        ranked.sort_by_key(|(score, _, _)| *score);
        let files = ranked
            .into_iter()
            .take(caps.file_hits)
            .map(|(_, path, name)| RemoteFileHit { path, name })
            .collect();

        let truncated = names.len() >= caps.name_lines || contents.len() >= caps.content_hits;
        Some(RemoteSearchOutput {
            files,
            contents: parse_grep_lines(content_text, caps.content_hits),
            truncated,
        })
    }
}

/// Limits applied while parsing remote output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseCaps {
    pub name_lines: usize,
    pub file_hits: usize,
    pub content_hits: usize,
}

impl Default for ParseCaps {
    fn default() -> Self {
        Self {
            name_lines: NAME_LINE_LIMIT,
            file_hits: 40,
            content_hits: 60,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFileHit {
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteContentHit {
    pub path: String,
    pub line: usize,
    pub preview: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteSearchOutput {
    pub files: Vec<RemoteFileHit>,
    pub contents: Vec<RemoteContentHit>,
    /// The command or the parser hit one of the caps.
    pub truncated: bool,
}

/// Parse `grep -n` output (`./path:line:text`) into content hits.
pub fn parse_grep_lines(output: &str, limit: usize) -> Vec<RemoteContentHit> {
    output
        .lines()
        .filter_map(parse_grep_line)
        .take(limit)
        .collect()
}

fn parse_grep_line(line: &str) -> Option<RemoteContentHit> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let mut parts = line.splitn(3, ':');
    let raw_path = parts.next()?;
    let line_number = parts.next()?.parse::<usize>().ok()?;
    let path = raw_path.trim_start_matches("./");
    if path.is_empty() || path_is_hidden(path) {
        return None;
    }
    Some(RemoteContentHit {
        path: path.to_string(),
        line: line_number,
        preview: parts.next().unwrap_or("").trim_end().to_string(),
    })
}

/// Parse `grep -l` output into workspace-relative paths.
pub fn parse_file_list(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.trim_start_matches("./").to_string())
        .collect()
}

fn glob_flags(patterns: &[String], flag: &str, quote: &impl Fn(&str) -> String) -> String {
    // grep's --include/--exclude match basenames; a path-shaped glob cannot be
    // expressed there, and silently dropping it was worse than skipping it
    // here. Keep the leading `**/` the settings UI adds out of the pattern.
    patterns
        .iter()
        .map(|pattern| pattern.trim_start_matches("**/"))
        .filter(|pattern| !pattern.is_empty() && !pattern.contains('/'))
        .map(|pattern| format!("{flag}={}", quote(pattern)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn path_is_hidden(path: &str) -> bool {
    path.split('/').any(|part| part.starts_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(options: SearchOptions, mode: SearchMode) -> SearchPlan {
        SearchPlan::new(options, mode)
    }

    fn quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    #[test]
    fn remote_file_search_splits_names_from_content() {
        let output =
            "./src/main.rs\n./README.md\n__COBDECK_FILE_SEARCH__\n./src/main.rs:3:fn main() {}\n";
        let parsed = plan(SearchOptions::default(), SearchMode::Matches { limit: 100 })
            .parse_remote(output, "main", ParseCaps::default())
            .unwrap();
        assert!(!parsed.truncated);
        // One fuzzy name hit (`README.md` has no "main" subsequence) plus one
        // content hit, matching the panel's two rows.
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, "src/main.rs");
        assert_eq!(parsed.files[0].name, "main.rs");
        assert_eq!(parsed.contents.len(), 1);
        assert_eq!(parsed.contents[0].path, "src/main.rs");
        assert_eq!(parsed.contents[0].line, 3);
        assert_eq!(parsed.contents[0].preview, "fn main() {}");

        assert!(
            plan(SearchOptions::default(), SearchMode::Matches { limit: 100 })
                .parse_remote("find: not found", "main", ParseCaps::default())
                .is_none()
        );
    }

    #[test]
    fn hidden_paths_are_dropped_from_both_lists() {
        let output = "./.hidden/x.rs\n./src/a.rs\n__COBDECK_FILE_SEARCH__\n./.git/x.rs:1:hit\n./src/a.rs:2:hit\n";
        let parsed = plan(SearchOptions::default(), SearchMode::Matches { limit: 100 })
            .parse_remote(output, "a", ParseCaps::default())
            .unwrap();
        assert!(parsed.files.iter().all(|hit| hit.path == "src/a.rs"));
        assert_eq!(parsed.contents.len(), 1);
        assert_eq!(parsed.contents[0].path, "src/a.rs");
    }

    #[test]
    fn caps_report_truncation() {
        let names = (0..5)
            .map(|index| format!("./f{index}.rs"))
            .collect::<Vec<_>>()
            .join("\n");
        let output = format!("{names}\n{MARKER}\n./f0.rs:1:hit\n");
        let parsed = plan(SearchOptions::default(), SearchMode::Matches { limit: 100 })
            .parse_remote(
                &output,
                "f",
                ParseCaps {
                    name_lines: 5,
                    file_hits: 2,
                    content_hits: 60,
                },
            )
            .unwrap();
        assert!(parsed.truncated);
        assert_eq!(parsed.files.len(), 2);
    }

    #[test]
    fn grep_lines_and_file_lists_share_one_parser() {
        let hits = parse_grep_lines("./src/a.rs:12:  let x = 1;\n./b.rs:3:bb\n", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "src/a.rs");
        assert_eq!(hits[0].line, 12);
        assert_eq!(hits[0].preview, "  let x = 1;");
        assert_eq!(
            parse_file_list("./src/a.rs\n./old name.rs\n"),
            vec!["src/a.rs".to_string(), "old name.rs".to_string()]
        );
    }

    #[test]
    fn the_command_applies_smart_case_and_glob_flags() {
        let mut options = SearchOptions {
            smart_case: true,
            whole_word: true,
            include: vec!["**/*.rs".to_string(), "src/**".to_string()],
            exclude: vec!["*.lock".to_string()],
            ..SearchOptions::default()
        };
        let command = plan(options.clone(), SearchMode::Matches { limit: 60 })
            .remote_command("/srv/app", "Needle", quote);
        assert!(command.contains("--include='*.rs'"), "{command}");
        // A path-shaped glob cannot be expressed by grep's basename flags.
        assert!(!command.contains("src/**"), "{command}");
        assert!(command.contains("--exclude='*.lock'"), "{command}");
        assert!(
            !command.contains(" -i "),
            "smart case must be case-sensitive"
        );
        assert!(command.contains(" -w "), "{command}");
        assert!(command.contains(" -F "), "{command}");

        options.smart_case = false;
        let command = plan(options, SearchMode::Content { limit: 10 })
            .remote_command("/srv/app", "needle", quote);
        assert!(command.contains(" -i "), "{command}");
        assert!(
            !command.contains(MARKER),
            "content-only output has no name list"
        );
        assert!(command.contains("head -10"), "{command}");

        let command = plan(SearchOptions::default(), SearchMode::Files { limit: 20 })
            .remote_command("/srv/app", "x", quote);
        assert!(command.contains(" -l "), "{command}");
        assert!(!command.contains(MARKER), "{command}");
    }

    #[test]
    fn remote_grep_does_not_follow_symlinks() {
        let command = plan(SearchOptions::default(), SearchMode::Content { limit: 5 })
            .remote_command("/srv/app", "x", quote);
        assert!(command.contains("grep -r -I"), "{command}");
        assert!(!command.contains("grep -R "), "{command}");
    }

    #[test]
    fn hidden_files_are_excluded_unless_requested() {
        let command = plan(SearchOptions::default(), SearchMode::Content { limit: 5 })
            .remote_command("/srv/app", "x", quote);
        assert!(command.contains("--exclude='.*'"), "{command}");
        let command = plan(
            SearchOptions {
                hidden: true,
                ..SearchOptions::default()
            },
            SearchMode::Content { limit: 5 },
        )
        .remote_command("/srv/app", "x", quote);
        assert!(!command.contains("--exclude='.*'"), "{command}");
    }
}
