//! Search planning for the two backends: the local walker and remote grep.
//!
//! The same [`SearchOptions`] compile into walker settings (used by
//! [`crate::search`]) and a remote grep command (used over SSH). Remote output
//! is parsed here as well, so the SEARCH panel and the command palette cannot
//! disagree about what a grep line means.

use regex::Regex;

use crate::{SearchOptions, VCS_DIRS};

/// Separates the file-name list from the content matches in remote output.
pub const MARKER: &str = cob_brand::FILE_SEARCH_MARKER;
/// Prefix of the exit-status lines the remote shell writes to stderr.
///
/// A pipeline's exit status belongs to its last command (`head`), so a grep or
/// find failure would otherwise be indistinguishable from zero matches. Each
/// stage prints its own status after it finishes; the caller strips these
/// lines from stderr before showing an error to the user.
pub const STATUS_MARKER: &str = "__COBDECK_EXIT__";
/// Exit code a pipeline stage reports when `head` closed its pipe after the cap
/// was reached (128 + SIGPIPE). This is a successful, truncated result.
pub const SIGPIPE_EXIT: u32 = 141;
/// Names the remote `find` pipeline may emit before it is cut off.
const NAME_LINE_LIMIT: usize = 1500;
/// Ignore files discovered per remote search (`.gitignore` / `.ignore`).
pub const IGNORE_FILE_LIMIT: usize = 500;

/// One remote pipeline stage and its exit status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteStageStatus {
    pub stage: String,
    pub code: u32,
}

/// Remove the `STATUS_MARKER` lines from stderr and return their statuses.
pub fn split_remote_status(stderr: &str) -> (String, Vec<RemoteStageStatus>) {
    let mut message = Vec::new();
    let mut statuses = Vec::new();
    for line in stderr.lines() {
        if let Some(rest) = line.trim_start().strip_prefix(STATUS_MARKER) {
            let mut parts = rest.split_whitespace();
            if let (Some(stage), Some(code), None) = (parts.next(), parts.next(), parts.next())
                && let Ok(code) = code.parse::<u32>()
            {
                statuses.push(RemoteStageStatus {
                    stage: stage.to_string(),
                    code,
                });
                continue;
            }
        }
        message.push(line);
    }
    (message.join("\n").trim().to_string(), statuses)
}

/// Shell fragment that reports the status of the command that just ran to
/// stderr. `$?` is expanded before `printf` runs.
fn tag_status(stage: &str) -> String {
    format!("printf '\\n{STATUS_MARKER} {stage} %s\\n' \"$?\" >&2")
}

/// `cd` into the workspace root, tagging the failure on stderr so the caller
/// cannot confuse it with grep's "no matches" exit code.
fn cd_prefix(root: &str, quote: &impl Fn(&str) -> String) -> String {
    format!(
        "cd {} || {{ printf '\\n{STATUS_MARKER} cd 1\\n' >&2; exit 1; }}",
        quote(root)
    )
}

/// `find` expression that prunes directories named in `names`. The `-type d`
/// guard is essential: a regular file named `target` or `build` is a real
/// search result and must not be pruned with the directory of that name.
fn directory_prune_expression(names: &[String], quote: &impl Fn(&str) -> String) -> String {
    let matches = names
        .iter()
        .map(|name| format!("-name {}", quote(name)))
        .collect::<Vec<_>>()
        .join(" -o ");
    format!("-type d {} {matches} {} -prune", quote("("), quote(")"))
}
/// Directories the remote backend skips by default.
///
/// This is the local walker's list (`crate::IGNORE_DIRS`), so both backends
/// hide the same dependency/build directories. Callers can replace it with
/// [`SearchPlan::with_exclude_dirs`] when settings say something different.
pub const DEFAULT_EXCLUDE_DIRS: &[&str] = crate::IGNORE_DIRS;

/// What the remote command should return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMode {
    /// Matching file paths only (SEARCH panel's filename mode).
    Names { limit: usize },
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
    /// Directory names the remote grep skips. Seeded from
    /// [`DEFAULT_EXCLUDE_DIRS`], replaceable with
    /// [`Self::with_exclude_dirs`].
    exclude_dirs: Vec<String>,
    /// Extra directory names learned after the plan was built, such as plain
    /// directory patterns from the workspace's root `.gitignore` files.
    extra_exclude_dirs: Vec<String>,
}

impl SearchPlan {
    pub fn new(options: SearchOptions, mode: SearchMode) -> Self {
        Self {
            options,
            mode,
            exclude_dirs: DEFAULT_EXCLUDE_DIRS
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            extra_exclude_dirs: Vec::new(),
        }
    }

    /// Replace the built-in directory names the remote backend skips.
    ///
    /// `SearchOptions::exclude` entries that name a plain directory are still
    /// added on top, so settings excludes keep working without this call. Use
    /// it when the caller has a trusted set that must replace the defaults;
    /// pass an empty iterator to disable the built-in list entirely.
    pub fn with_exclude_dirs(mut self, dirs: impl IntoIterator<Item = String>) -> Self {
        self.exclude_dirs = dirs
            .into_iter()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect();
        self
    }

    /// Add directory names on top of the built-in and settings excludes.
    ///
    /// The remote backend uses this to push safely translatable root
    /// `.gitignore` directory patterns into `grep --exclude-dir` /
    /// `find -prune`, so ignored trees are not scanned and cannot fill the
    /// output cap before client-side filtering.
    pub fn with_extra_exclude_dirs(mut self, dirs: impl IntoIterator<Item = String>) -> Self {
        for name in dirs {
            let name = name.trim().to_string();
            if !name.is_empty() && !self.extra_exclude_dirs.contains(&name) {
                self.extra_exclude_dirs.push(name);
            }
        }
        self
    }

    pub fn options(&self) -> &SearchOptions {
        &self.options
    }

    pub fn mode(&self) -> SearchMode {
        self.mode
    }

    /// Directories to skip: the plan's list, settings excludes that name a
    /// plain directory (`target`, `target/`, `**/target`), and any extra names
    /// added by the caller. A wildcard file glob stays a `--exclude` and is
    /// not promoted to `--exclude-dir`.
    fn effective_exclude_dirs(&self) -> Vec<String> {
        let mut dirs = self.exclude_dirs.clone();
        for pattern in &self.options.exclude {
            if let Some(name) = directory_pattern_name(pattern)
                && !dirs.iter().any(|existing| existing == &name)
            {
                dirs.push(name);
            }
        }
        for name in &self.extra_exclude_dirs {
            if !dirs.iter().any(|existing| existing == name) {
                dirs.push(name.clone());
            }
        }
        dirs
    }

    /// Directory names used for `find -prune`: VCS metadata first, then the
    /// configured excludes (deduplicated).
    fn prune_dir_names(&self) -> Vec<String> {
        let mut dirs: Vec<String> = VCS_DIRS.iter().map(|name| (*name).to_string()).collect();
        for name in self.effective_exclude_dirs() {
            if !dirs.contains(&name) {
                dirs.push(name);
            }
        }
        dirs
    }

    fn exclude_dir_flags(&self, quote: &impl Fn(&str) -> String) -> String {
        let dirs = self.effective_exclude_dirs();
        if dirs.is_empty() {
            return String::new();
        }
        let flags = dirs
            .iter()
            .map(|name| format!("--exclude-dir={}", quote(name)))
            .collect::<Vec<_>>()
            .join(" ");
        format!(" {flags}")
    }

    fn mode_limit(&self) -> usize {
        match self.mode {
            SearchMode::Names { limit }
            | SearchMode::Matches { limit }
            | SearchMode::Content { limit }
            | SearchMode::Files { limit } => limit,
        }
    }

    /// POSIX shell command for `root`. `quote` is the app's single quoting
    /// rule (`cob_session::posix_quote`).
    pub fn remote_command(
        &self,
        root: &str,
        query: &str,
        quote: impl Fn(&str) -> String,
    ) -> String {
        // Every pipeline stage tags its own exit status on stderr because the
        // shell reports only `head`'s status for the pipeline. Errors are not
        // redirected: the caller reads stderr and shows it, so a missing
        // `find`/`grep` or an unreadable directory is visible instead of
        // looking like an empty result.
        let cd = cd_prefix(root, &quote);
        match self.mode {
            SearchMode::Names { .. } => {
                let find = self.name_filter_pipeline(query, &quote);
                format!("{cd}; {find}; printf '\\n{MARKER}\\n'")
            }
            SearchMode::Matches { .. } => {
                let find = self.name_filter_pipeline(query, &quote);
                let grep = self.content_grep_pipeline(query, &quote);
                format!("{cd}; {find}; printf '\\n{MARKER}\\n'; {grep}")
            }
            SearchMode::Content { .. } | SearchMode::Files { .. } => {
                let grep = self.content_grep_pipeline(query, &quote);
                format!("{cd}; {grep}")
            }
        }
    }

    /// List the workspace's `.gitignore` and `.ignore` files so the caller can
    /// read them over SFTP and filter remote hits with the same rules as the
    /// local walker. VCS metadata and built-in dependency directories are not
    /// descended.
    pub fn ignore_files_command(&self, root: &str, quote: impl Fn(&str) -> String) -> String {
        let dirs = self.prune_dir_names();
        let prune = directory_prune_expression(&dirs, &quote);
        format!(
            "cd {} || exit 1; find . {} {prune} {} -o -type f {} -name {} -o -name {} {} -print | head -{}",
            quote(root),
            quote("("),
            quote(")"),
            quote("("),
            quote(".gitignore"),
            quote(".ignore"),
            quote(")"),
            IGNORE_FILE_LIMIT.saturating_add(1),
        )
    }

    fn name_find_invocation(&self, quote: &impl Fn(&str) -> String) -> String {
        let dirs = self.prune_dir_names();
        let dir_prune = directory_prune_expression(&dirs, quote);
        if self.options.hidden {
            return format!(
                "find . {} {dir_prune} {} -o -type f -print",
                quote("("),
                quote(")")
            );
        }
        let hidden_prune = format!("-path {} -prune", quote("*/.*"));
        format!(
            "find . {} {hidden_prune} -o {dir_prune} {} -o -type f -print",
            quote("("),
            quote(")"),
        )
    }

    /// Server-side filename pipeline. The query is filtered before the line
    /// cap so a large repository cannot fill the first 1500 rows with unrelated
    /// paths. The same case, whole-word and regex toggles used by content
    /// search also apply here. One extra line is requested so the parser can
    /// tell "exactly at the cap" from "truncated".
    fn name_filter_pipeline(&self, query: &str, quote: &impl Fn(&str) -> String) -> String {
        let query = query.trim();
        let find = self.name_find_invocation(quote);
        let mut flags = if self.options.regex { "-E" } else { "-F" }.to_string();
        if !self.options.effective_case_sensitive(query) {
            flags.push('i');
        }
        if self.options.whole_word {
            flags.push('w');
        }
        // `find -print` prefixes every path with `./`. Strip that prefix before
        // matching so an anchored regex such as `^src/lib\.rs$` behaves the
        // same locally and remotely.
        format!(
            "{{ {find}; {}; }} | sed 's#^\\./##' | {{ grep {flags} -e {}; {}; }} | head -{}",
            tag_status("find"),
            quote(query),
            tag_status("name-filter"),
            NAME_LINE_LIMIT.saturating_add(1),
        )
    }

    fn grep_invocation(&self, query: &str, quote: &impl Fn(&str) -> String) -> String {
        let options = &self.options;
        // `-r` (not `-R`): symlinks inside the tree must not be followed, or a
        // link can expose files outside the remote workspace root.
        let mut flags: Vec<String> = vec!["-r".into(), "-I".into()];
        match self.mode {
            SearchMode::Files { .. } => flags.push("-l".into()),
            SearchMode::Names { .. } | SearchMode::Matches { .. } | SearchMode::Content { .. } => {
                flags.push("-n".into())
            }
        }
        // Smart case is applied here, not left to the caller: a query with an
        // uppercase character is case-sensitive on both backends.
        if !options.effective_case_sensitive(query) {
            flags.push("-i".into());
        }
        if options.whole_word {
            flags.push("-w".into());
        }
        flags.push(if options.regex { "-E" } else { "-F" }.into());
        // Context lines only matter to the SEARCH panel; the command palette
        // parses the same output shape and would just render more rows. The cap
        // matches the local walker (`SearchOptions::context_lines.min(20)`).
        let context = options.context_lines.min(20);
        if context > 0 && matches!(self.mode, SearchMode::Matches { .. }) {
            flags.push(format!("-C {context}"));
        }

        let include = glob_flags(&options.include, "--include", quote);
        let exclude = glob_flags(&options.exclude, "--exclude", quote);
        // The local walker hides dotfiles/directories unless asked and always
        // skips VCS metadata. `--exclude` only filters file basenames, so a
        // hidden directory such as `.git` still descends unless it is also
        // listed in `--exclude-dir`.
        let hidden = if options.hidden {
            VCS_DIRS
                .iter()
                .map(|name| format!(" --exclude-dir={}", quote(name)))
                .collect::<String>()
        } else {
            // Do not use `--exclude-dir='.*'`: GNU grep 3.1 tests the '.' start
            // directory against that pattern and skips the whole search. These
            // two patterns match every hidden directory but neither '.' nor '..'.
            format!(
                " --exclude={} --exclude-dir={} --exclude-dir={}",
                quote(".*"),
                quote(".[!.]*"),
                quote("..?*"),
            )
        };
        let exclude_dirs = self.exclude_dir_flags(quote);
        // No `2>/dev/null`: the caller surfaces stderr (a bad option, an
        // unreadable file) instead of silently showing no matches.
        format!(
            "grep {} {} {}{hidden}{exclude_dirs} -e {} .",
            flags.join(" "),
            include,
            exclude,
            quote(query),
        )
    }

    fn content_grep_pipeline(&self, query: &str, quote: &impl Fn(&str) -> String) -> String {
        let grep = self.grep_invocation(query, quote);
        // Ask for one line more than the cap so an exact fit is not reported as
        // truncated; the parser drops the extra line.
        let requested = self.mode_limit().saturating_add(1);
        format!("{{ {grep}; {}; }} | head -{requested}", tag_status("grep"))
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
        let matcher = crate::build_matcher(query.trim(), &self.options).ok()?;
        let names_truncated = names.len() > caps.name_lines;
        let mut ranked = Vec::new();
        for line in names.iter().take(caps.name_lines) {
            let path = line.strip_prefix("./").unwrap_or(line);
            if path.is_empty() {
                continue;
            }
            if path_is_vcs(path) || (!self.options.hidden && path_is_hidden(path)) {
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or(path);
            if let Some(score) = crate::file_match_score(&matcher, name, path) {
                ranked.push((score, path.to_string(), name.to_string()));
            }
        }
        ranked.sort_by_key(|(score, _, _)| *score);
        let files_truncated = ranked.len() > caps.file_hits;
        let files = ranked
            .into_iter()
            .take(caps.file_hits)
            .map(|(_, path, name)| RemoteFileHit { path, name })
            .collect();

        let contents_all = parse_grep_lines_with_matcher(
            content_text,
            caps.content_hits.saturating_add(1),
            self.options.hidden,
            Some(&matcher),
        );
        let contents_truncated = contents_all.len() > caps.content_hits;
        let contents = contents_all.into_iter().take(caps.content_hits).collect();
        let truncated = names_truncated || files_truncated || contents_truncated;
        Some(RemoteSearchOutput {
            files,
            contents,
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
    /// `grep -C` context, in file order. Empty when the request did not ask
    /// for context or the match sits at the group boundary.
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteSearchOutput {
    pub files: Vec<RemoteFileHit>,
    pub contents: Vec<RemoteContentHit>,
    /// The command or the parser hit one of the caps.
    pub truncated: bool,
}

/// Parse `grep -n` output (`./path:line:text`) into content hits, attaching
/// `grep -C` context (`./path-line-text`) to the neighbouring match. A `--`
/// line ends one context group; grep emits it when matches are not adjacent.
///
/// Match previews are windowed around the match and capped like the local
/// walker, so one minified line cannot fill the SSH output budget or the UI.
pub fn parse_grep_lines(
    output: &str,
    limit: usize,
    include_hidden: bool,
    query: &str,
    options: &SearchOptions,
) -> Vec<RemoteContentHit> {
    let matcher = crate::build_matcher(query.trim(), options).ok();
    parse_grep_lines_with_matcher(output, limit, include_hidden, matcher.as_ref())
}

fn parse_grep_lines_with_matcher(
    output: &str,
    limit: usize,
    include_hidden: bool,
    matcher: Option<&Regex>,
) -> Vec<RemoteContentHit> {
    let mut hits = Vec::new();
    let mut group: Vec<GrepEntry> = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "--" {
            flush_group(&mut group, &mut hits, limit);
            continue;
        }
        if let Some(hit) = parse_grep_line(line, include_hidden, matcher) {
            group.push(GrepEntry::Match(hit));
        } else if let Some(text) = parse_grep_context_line(line, include_hidden) {
            group.push(GrepEntry::Context(text));
        }
    }
    flush_group(&mut group, &mut hits, limit);
    hits.truncate(limit);
    hits
}

/// Build the preview shown in the panel: keep at most [`crate::PREVIEW_CHARS`]
/// characters, centered on the first match when the matcher finds one in the
/// line, otherwise the line's prefix.
fn window_preview(line: &str, matcher: Option<&Regex>) -> String {
    let budget = crate::PREVIEW_CHARS;
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= budget {
        return line.to_string();
    }
    let (start_char, match_chars) = match matcher.and_then(|matcher| matcher.find(line)) {
        Some(found) => (
            line[..found.start()].chars().count(),
            line[found.start()..found.end()].chars().count(),
        ),
        None => (0, 0),
    };
    let match_chars = match_chars.min(budget);
    let context = (budget.saturating_sub(match_chars)) / 2;
    let mut from = start_char.saturating_sub(context);
    if from + budget > chars.len() {
        from = chars.len().saturating_sub(budget);
    }
    let to = (from + budget).min(chars.len());
    chars[from..to].iter().collect()
}

fn cap_preview_chars(line: &str) -> String {
    line.chars().take(crate::PREVIEW_CHARS).collect()
}

enum GrepEntry {
    Match(RemoteContentHit),
    Context(String),
}

/// Turn one grep context group into hits. Context between two matches belongs
/// to both (`context_after` of the first, `context_before` of the second),
/// matching the local walker, which slices the same file lines both ways.
fn flush_group(group: &mut Vec<GrepEntry>, hits: &mut Vec<RemoteContentHit>, limit: usize) {
    for (index, entry) in group.iter().enumerate() {
        if hits.len() >= limit {
            break;
        }
        let GrepEntry::Match(hit) = entry else {
            continue;
        };
        let mut hit = hit.clone();
        for entry in group[..index].iter().rev() {
            let GrepEntry::Context(text) = entry else {
                break;
            };
            hit.context_before.push(text.clone());
        }
        hit.context_before.reverse();
        for entry in &group[index + 1..] {
            let GrepEntry::Context(text) = entry else {
                break;
            };
            hit.context_after.push(text.clone());
        }
        hits.push(hit);
    }
    group.clear();
}

fn parse_grep_line(
    line: &str,
    include_hidden: bool,
    matcher: Option<&Regex>,
) -> Option<RemoteContentHit> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let mut parts = line.splitn(3, ':');
    let raw_path = parts.next()?;
    let line_number = parts.next()?.parse::<usize>().ok()?;
    let path = raw_path.trim_start_matches("./");
    if path.is_empty() || path_is_vcs(path) || (!include_hidden && path_is_hidden(path)) {
        return None;
    }
    Some(RemoteContentHit {
        path: path.to_string(),
        line: line_number,
        preview: window_preview(parts.next().unwrap_or("").trim_end(), matcher),
        context_before: Vec::new(),
        context_after: Vec::new(),
    })
}

/// `grep -C` prints context as `./path-line-text`. Ambiguity with a hyphenated
/// path or text is inherent to this format; the numeric second field is what
/// distinguishes it from any other line.
fn parse_grep_context_line(line: &str, include_hidden: bool) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let mut parts = line.splitn(3, '-');
    let raw_path = parts.next()?;
    parts.next()?.parse::<usize>().ok()?;
    let path = raw_path.trim_start_matches("./");
    if path.is_empty() || path_is_vcs(path) || (!include_hidden && path_is_hidden(path)) {
        return None;
    }
    Some(cap_preview_chars(parts.next().unwrap_or("").trim_end()))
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

/// A settings exclude that names a plain directory. `**/target`, `target/`
/// and `./target` all yield `target`; anything with a wildcard or a slash is
/// a file pattern and stays a `--exclude`.
fn directory_pattern_name(pattern: &str) -> Option<String> {
    let pattern = pattern.trim();
    let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
    let pattern = pattern.strip_prefix("**/").unwrap_or(pattern);
    let pattern = pattern.strip_suffix('/').unwrap_or(pattern);
    if pattern.is_empty() {
        return None;
    }
    if pattern
        .chars()
        .any(|ch| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}'))
    {
        return None;
    }
    if pattern.contains('/') {
        return None;
    }
    Some(pattern.to_string())
}

fn path_is_hidden(path: &str) -> bool {
    path.split('/').any(|part| part.starts_with('.'))
}

fn path_is_vcs(path: &str) -> bool {
    path.split('/').any(|part| VCS_DIRS.contains(&part))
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
        // One filename hit plus one content hit, matching the panel's two rows.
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
    fn remote_name_search_filters_before_head_and_skips_content_grep() {
        let command = plan(SearchOptions::default(), SearchMode::Names { limit: 80 })
            .remote_command("/srv/app", "xtest_net.py", quote);
        assert!(command.contains("grep -Fi -e 'xtest_net.py'"), "{command}");
        assert!(command.contains("-path '*/.*'"), "{command}");
        assert!(command.contains("-name 'node_modules'"), "{command}");
        assert!(command.contains(MARKER), "{command}");
        assert!(!command.contains("grep -r -I"), "{command}");
        assert!(
            command.find("grep -Fi").unwrap() < command.find("head -").unwrap(),
            "the query must be filtered before the line cap: {command}"
        );

        let output = "./tmp/xtest_pending/xtest_pending_20261209.jsonl.replay.sent\n\
                      ./lib/utils/hvg_scripts/xtest/web/xtest_net.py\n\
                      __COBDECK_FILE_SEARCH__\n";
        let parsed = plan(SearchOptions::default(), SearchMode::Names { limit: 80 })
            .parse_remote(output, "xtest_net.py", ParseCaps::default())
            .unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(
            parsed.files[0].path,
            "lib/utils/hvg_scripts/xtest/web/xtest_net.py"
        );
    }

    #[test]
    fn remote_name_search_uses_the_search_box_options() {
        let options = SearchOptions {
            case_sensitive: true,
            whole_word: true,
            regex: true,
            ..SearchOptions::default()
        };
        let command = plan(options.clone(), SearchMode::Names { limit: 80 }).remote_command(
            "/srv/app",
            r"^src/pvuser\.py$",
            quote,
        );
        assert!(command.contains("sed 's#^\\./##'"), "{command}");
        assert!(
            command.contains(r"grep -Ew -e '^src/pvuser\.py$'"),
            "{command}"
        );
        assert!(!command.contains("grep -Eiw"), "{command}");

        let output = "./src/PVUSER.py\n./src/pvuser.py\n./src/my_pvuser.py\n\
                      __COBDECK_FILE_SEARCH__\n";
        let parsed = plan(
            SearchOptions {
                regex: false,
                whole_word: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
            SearchMode::Names { limit: 80 },
        )
        .parse_remote(output, "pvuser", ParseCaps::default())
        .unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, "src/pvuser.py");

        let parsed = plan(options, SearchMode::Names { limit: 80 })
            .parse_remote(
                "./src/pvuser.py\n./other/pvuser.py\n__COBDECK_FILE_SEARCH__\n",
                r"^src/pvuser\.py$",
                ParseCaps::default(),
            )
            .unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, "src/pvuser.py");
    }

    #[test]
    fn hidden_paths_are_kept_when_the_hidden_option_is_enabled() {
        let options = SearchOptions {
            hidden: true,
            ..SearchOptions::default()
        };
        let output = "./.github/workflows/ci.yml\n./.git/config\n./src/a.rs\n\
                      __COBDECK_FILE_SEARCH__\n\
                      ./.github/workflows/ci.yml:2:github workflow\n\
                      ./.git/config:1:github\n";
        let parsed = plan(options, SearchMode::Matches { limit: 100 })
            .parse_remote(output, "github", ParseCaps::default())
            .unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, ".github/workflows/ci.yml");
        assert_eq!(parsed.contents.len(), 1);
        assert_eq!(parsed.contents[0].path, ".github/workflows/ci.yml");
        assert_eq!(parsed.contents[0].preview, "github workflow");
    }

    #[test]
    fn ignore_discovery_prunes_builtins_and_lists_gitignore_files() {
        let command = plan(SearchOptions::default(), SearchMode::Content { limit: 5 })
            .ignore_files_command("/srv/app", quote);
        assert!(command.contains("cd '/srv/app' || exit 1"), "{command}");
        assert!(
            command.contains("find . '(' -type d '(' -name '.git'"),
            "{command}"
        );
        assert!(command.contains("-name 'node_modules'"), "{command}");
        assert!(
            command.contains("-type f '(' -name '.gitignore' -o -name '.ignore' ')' -print"),
            "{command}"
        );
        assert!(command.contains("head -501"), "{command}");
    }

    #[test]
    fn hidden_name_search_still_prunes_vcs_metadata() {
        let options = SearchOptions {
            hidden: true,
            ..SearchOptions::default()
        };
        let command = plan(options, SearchMode::Names { limit: 10 })
            .remote_command("/srv/app", "github", quote);
        assert!(!command.contains("*/.*"), "{command}");
        for name in [".git", ".hg", ".svn"] {
            assert!(command.contains(&format!("-name '{name}'")), "{command}");
        }
        assert!(command.contains("-name 'node_modules'"), "{command}");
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
        let names = (0..6)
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
    fn exact_name_and_content_caps_are_not_flagged_as_truncated() {
        let names = "./f0.rs\n./f1.rs\n./f2.rs";
        let output = format!("{names}\n{MARKER}\n./f0.rs:1:hit\n./f1.rs:2:hit\n");
        let exact = plan(SearchOptions::default(), SearchMode::Matches { limit: 10 })
            .parse_remote(
                &output,
                "hit",
                ParseCaps {
                    name_lines: 3,
                    file_hits: 3,
                    content_hits: 2,
                },
            )
            .unwrap();
        assert!(!exact.truncated, "{exact:?}");
        assert_eq!(exact.contents.len(), 2);

        let extra = format!("{names}\n{MARKER}\n./f0.rs:1:hit\n./f1.rs:2:hit\n./f2.rs:3:hit\n");
        let capped = plan(SearchOptions::default(), SearchMode::Matches { limit: 10 })
            .parse_remote(
                &extra,
                "hit",
                ParseCaps {
                    name_lines: 3,
                    file_hits: 3,
                    content_hits: 2,
                },
            )
            .unwrap();
        assert!(capped.truncated);
        assert_eq!(capped.contents.len(), 2);
    }

    #[test]
    fn file_hit_caps_report_truncation_without_flagging_exact_fits() {
        let exact = format!("./src/main.rs\n./src/main2.rs\n{MARKER}\n");
        let exact = plan(SearchOptions::default(), SearchMode::Names { limit: 2 })
            .parse_remote(
                &exact,
                "main",
                ParseCaps {
                    file_hits: 2,
                    ..ParseCaps::default()
                },
            )
            .unwrap();
        assert_eq!(exact.files.len(), 2);
        assert!(!exact.truncated);

        let capped = format!("./src/main.rs\n./src/main2.rs\n./src/main3.rs\n{MARKER}\n");
        let capped = plan(SearchOptions::default(), SearchMode::Names { limit: 2 })
            .parse_remote(
                &capped,
                "main",
                ParseCaps {
                    file_hits: 2,
                    ..ParseCaps::default()
                },
            )
            .unwrap();
        assert_eq!(capped.files.len(), 2);
        assert!(capped.truncated);
    }

    #[test]
    fn remote_matches_request_and_attach_context_lines() {
        let options = SearchOptions {
            context_lines: 2,
            ..SearchOptions::default()
        };
        let command = plan(options.clone(), SearchMode::Matches { limit: 100 })
            .remote_command("/srv/app", "hit", quote);
        assert!(command.contains("-C 2"), "{command}");

        // The command palette reuses the content parser; context there would
        // only add rows it never displays.
        let command = plan(options, SearchMode::Content { limit: 10 })
            .remote_command("/srv/app", "hit", quote);
        assert!(!command.contains(" -C "), "{command}");

        let output = "./a.rs\n__COBDECK_FILE_SEARCH__\n\
                      ./a.rs-1-before\n\
                      ./a.rs:2:hit one\n\
                      ./a.rs-3-middle\n\
                      ./a.rs:4:hit two\n\
                      ./a.rs-5-after\n\
                      --\n\
                      ./b.rs:9:other\n";
        let parsed = plan(SearchOptions::default(), SearchMode::Matches { limit: 100 })
            .parse_remote(output, "hit", ParseCaps::default())
            .unwrap();
        assert_eq!(parsed.contents.len(), 3);
        // Context between two hits belongs to both, like the local walker.
        assert_eq!(parsed.contents[0].context_before, vec!["before"]);
        assert_eq!(parsed.contents[0].context_after, vec!["middle"]);
        assert_eq!(parsed.contents[1].context_before, vec!["middle"]);
        assert_eq!(parsed.contents[1].context_after, vec!["after"]);
        assert!(parsed.contents[2].context_before.is_empty());
        assert_eq!(parsed.contents[2].path, "b.rs");
    }

    #[test]
    fn context_and_separator_lines_are_not_hits() {
        let options = SearchOptions::default();
        assert!(parse_grep_lines("./a.rs-3:only context\n", 10, false, "", &options).is_empty());
        assert!(parse_grep_lines("./a.rs-3-only context\n", 10, false, "", &options).is_empty());
        assert!(parse_grep_lines("--\n", 10, false, "", &options).is_empty());
    }

    #[test]
    fn grep_lines_and_file_lists_share_one_parser() {
        let options = SearchOptions::default();
        let hits = parse_grep_lines(
            "./src/a.rs:12:  let x = 1;\n./b.rs:3:bb\n",
            10,
            false,
            "x",
            &options,
        );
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
    fn long_remote_previews_are_windowed_around_the_match() {
        let options = SearchOptions::default();
        let prefix = "a".repeat(400);
        let suffix = "b".repeat(400);
        let line = format!("./min.js:1:{prefix}needle{suffix}");
        let hits = parse_grep_lines(&line, 10, false, "needle", &options);
        assert_eq!(hits.len(), 1);
        let preview = &hits[0].preview;
        assert_eq!(preview.chars().count(), crate::PREVIEW_CHARS);
        assert!(preview.contains("needle"), "{preview}");

        // A stored expression longer than the budget is still capped.
        let huge = format!("./min.js:1:{}", "x".repeat(1000));
        let hits = parse_grep_lines(&huge, 10, false, "x+", &options);
        assert_eq!(hits[0].preview.chars().count(), crate::PREVIEW_CHARS);
    }

    #[test]
    fn status_tags_are_split_from_stderr() {
        let stderr = "grep: unrecognized option '--exclude-dir'\n\
                      \n__COBDECK_EXIT__ grep 2\n";
        let (message, statuses) = split_remote_status(stderr);
        assert_eq!(message, "grep: unrecognized option '--exclude-dir'");
        assert_eq!(
            statuses,
            vec![RemoteStageStatus {
                stage: "grep".to_string(),
                code: 2,
            }]
        );
        let (message, statuses) = split_remote_status("plain error\n");
        assert_eq!(message, "plain error");
        assert!(statuses.is_empty());
    }

    #[test]
    fn remote_commands_tag_each_pipeline_stage() {
        let names = plan(SearchOptions::default(), SearchMode::Names { limit: 10 })
            .remote_command("/srv/app", "needle", quote);
        assert!(names.contains("__COBDECK_EXIT__ find"), "{names}");
        assert!(names.contains("__COBDECK_EXIT__ name-filter"), "{names}");
        assert!(names.contains("cd '/srv/app' || {"), "{names}");
        assert!(names.contains("head -1501"), "{names}");

        let content = plan(SearchOptions::default(), SearchMode::Content { limit: 10 })
            .remote_command("/srv/app", "needle", quote);
        assert!(content.contains("__COBDECK_EXIT__ grep"), "{content}");
        assert!(content.contains("head -11"), "{content}");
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
        assert!(command.contains("head -11"), "{command}");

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
    fn remote_commands_do_not_redirect_stderr() {
        for mode in [
            SearchMode::Names { limit: 10 },
            SearchMode::Matches { limit: 10 },
            SearchMode::Content { limit: 10 },
            SearchMode::Files { limit: 10 },
        ] {
            let command =
                plan(SearchOptions::default(), mode).remote_command("/srv/app", "x", quote);
            assert!(
                !command.contains("2>/dev/null"),
                "stderr must reach the caller: {command}"
            );
        }
    }

    #[test]
    fn remote_exclude_dirs_match_the_local_defaults_and_can_be_replaced() {
        let command = plan(SearchOptions::default(), SearchMode::Content { limit: 5 })
            .remote_command("/srv/app", "x", quote);
        // The remote list now covers every directory the local walker hides.
        for name in DEFAULT_EXCLUDE_DIRS {
            assert!(
                command.contains(&format!("--exclude-dir='{name}'")),
                "{name} is missing from {command}"
            );
        }

        let command = plan(SearchOptions::default(), SearchMode::Content { limit: 5 })
            .with_exclude_dirs(vec!["vendor".to_string()])
            .remote_command("/srv/app", "x", quote);
        assert!(command.contains("--exclude-dir='vendor'"), "{command}");
        assert!(!command.contains("--exclude-dir='target'"), "{command}");

        let command = plan(SearchOptions::default(), SearchMode::Matches { limit: 5 })
            .with_exclude_dirs(Vec::new())
            .remote_command("/srv/app", "x", quote);
        // Hidden-directory pruning is not part of the configurable exclude
        // list, so the default hidden-dir patterns stay while the built-ins
        // and user excludes are gone.
        assert!(!command.contains("--exclude-dir='target'"), "{command}");
        assert!(!command.contains("node_modules"), "{command}");
        // With no excludes, the hidden-path prune and VCS metadata stay.
        assert!(
            command.contains(
                "find . '(' -path '*/.*' -prune -o -type d '(' -name '.git' -o -name '.hg' -o -name '.svn' ')' -prune ')' -o -type f -print"
            ),
            "{command}"
        );
        assert!(command.contains("grep -Fi -e 'x'"), "{command}");
    }

    #[test]
    fn find_prunes_only_directories_named_like_excludes() {
        let options = SearchOptions {
            hidden: true,
            ..SearchOptions::default()
        };
        let command = plan(options, SearchMode::Names { limit: 10 })
            .remote_command("/srv/app", "target", quote);
        // `target` as a file stays a result; only a directory is pruned.
        assert!(
            command.contains(
                "-type d '(' -name '.git' -o -name '.hg' -o -name '.svn' -o -name 'node_modules' -o -name 'dist' -o -name 'target'"
            ),
            "{command}"
        );
    }

    #[test]
    fn extra_exclude_dirs_reach_both_grep_and_find() {
        let command = plan(SearchOptions::default(), SearchMode::Matches { limit: 10 })
            .with_extra_exclude_dirs(vec!["logs".to_string(), "logs".to_string()])
            .remote_command("/srv/app", "x", quote);
        assert_eq!(
            command.matches("--exclude-dir='logs'").count(),
            1,
            "{command}"
        );
        assert!(command.contains("-type d '(' -name '.git'"), "{command}");
        assert!(command.contains("-name 'logs'"), "{command}");
    }

    #[test]
    fn settings_excludes_promote_plain_directories_only() {
        let options = SearchOptions {
            exclude: vec![
                "**/vendor/".to_string(),
                "*.lock".to_string(),
                "src/generated".to_string(),
            ],
            ..SearchOptions::default()
        };
        let command =
            plan(options, SearchMode::Content { limit: 5 }).remote_command("/srv/app", "x", quote);
        assert!(command.contains("--exclude-dir='vendor'"), "{command}");
        assert!(!command.contains("--exclude-dir='*.lock'"), "{command}");
        assert!(
            !command.contains("--exclude-dir='src/generated'"),
            "{command}"
        );
        assert!(command.contains("--exclude='*.lock'"), "{command}");

        // The name-list step applies the same directory set.
        let options = SearchOptions {
            exclude: vec!["vendor".to_string()],
            ..SearchOptions::default()
        };
        let command =
            plan(options, SearchMode::Matches { limit: 5 }).remote_command("/srv/app", "x", quote);
        assert!(command.contains("-name 'vendor'"), "{command}");
    }

    #[test]
    fn hidden_files_are_excluded_unless_requested() {
        let command = plan(SearchOptions::default(), SearchMode::Content { limit: 5 })
            .remote_command("/srv/app", "x", quote);
        assert!(command.contains("--exclude='.*'"), "{command}");
        // GNU grep 3.1 matches the search's own '.' root against
        // `--exclude-dir='.*'` and returns no matches, so hidden directories
        // must be excluded without matching '.' or '..'.
        assert!(!command.contains("--exclude-dir='.*'"), "{command}");
        assert!(command.contains("--exclude-dir='.[!.]*'"), "{command}");
        assert!(command.contains("--exclude-dir='..?*'"), "{command}");
        let command = plan(
            SearchOptions {
                hidden: true,
                ..SearchOptions::default()
            },
            SearchMode::Content { limit: 5 },
        )
        .remote_command("/srv/app", "x", quote);
        assert!(!command.contains("--exclude='.*'"), "{command}");
        assert!(!command.contains("--exclude-dir='.*'"), "{command}");
        assert!(!command.contains(".[!.]*"), "{command}");
        assert!(!command.contains("..?*"), "{command}");
        for name in [".git", ".hg", ".svn"] {
            assert!(
                command.contains(&format!("--exclude-dir='{name}'")),
                "hidden mode must still skip VCS metadata {name}: {command}"
            );
        }
    }
}
