//! Workspace-scoped content search with literal/regex modes and hard caps.

pub mod ignore_rules;
mod index;
pub mod plan;
pub use index::SearchIndex;

use std::fs;
use std::path::Path;
use std::time::Instant;

use regex::{Regex, RegexBuilder};

const IGNORE_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "target",
    ".venv",
    "venv",
    cob_brand::HIDDEN_DIR,
    "build",
    ".next",
    "__pycache__",
];
/// VCS metadata directories are never searched, even when hidden entries are
/// included. Matches VS Code's default `files.exclude`.
pub(crate) const VCS_DIRS: &[&str] = &[".git", ".hg", ".svn"];
/// Editing these files can add or remove other files from the catalog.
pub fn is_ignore_rule(path: &str) -> bool {
    matches!(path.rsplit('/').next(), Some(".ignore" | ".gitignore"))
        || path == ".git/info/exclude"
        || path.ends_with("/.git/info/exclude")
}

/// Whether a workspace-relative watcher path can change a search result.
/// Ignore metadata churn from Git and build tools, but keep ignore rules live.
pub fn affects_search(path: &str) -> bool {
    path == ".git/info/exclude"
        || path.ends_with("/.git/info/exclude")
        || !path
            .rsplit('/')
            .skip(1)
            .any(|dir| IGNORE_DIRS.contains(&dir) || VCS_DIRS.contains(&dir))
}

const MAX_FILE_BYTES: u64 = 1024 * 1024;
pub(crate) const PREVIEW_CHARS: usize = 240;

#[derive(Clone, Debug)]
pub struct SearchOptions {
    /// Allow lower-ranked subsequence hits in plain file-name searches.
    pub fuzzy: bool,
    /// Explicit refresh bypasses any previously built workspace snapshot.
    pub refresh_index: bool,
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_word: bool,
    /// Fold case only when the query contains no uppercase character.
    pub smart_case: bool,
    pub hidden: bool,
    /// Maximum number of matches returned; `0` means unlimited.
    pub limit: usize,
    pub timeout_ms: u64,
    pub max_files: usize,
    /// Extra gitignore-style exclude globs supplied by settings.
    pub exclude: Vec<String>,
    /// Search-specific include globs. Empty means every file.
    pub include: Vec<String>,
    /// Keep the case pattern of the matched text when replacing.
    pub preserve_case: bool,
    /// Context lines included before and after each match.
    pub context_lines: usize,
    /// Let a regex span line breaks.
    pub multiline: bool,
    /// Apply `.gitignore`/`.ignore` rules.
    pub use_gitignore: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            fuzzy: false,
            refresh_index: false,
            case_sensitive: false,
            regex: false,
            whole_word: false,
            smart_case: false,
            hidden: false,
            limit: 100,
            timeout_ms: 2000,
            max_files: 5000,
            exclude: Vec::new(),
            include: Vec::new(),
            preserve_case: false,
            context_lines: 0,
            multiline: false,
            use_gitignore: true,
        }
    }
}

impl SearchOptions {
    /// Case sensitivity after applying smart case.
    pub fn effective_case_sensitive(&self, query: &str) -> bool {
        self.case_sensitive || (self.smart_case && query.chars().any(char::is_uppercase))
    }
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub preview: String,
    pub match_start: usize,
    pub match_len: usize,
    /// Absolute byte range of the match in the file.
    pub start: usize,
    pub end: usize,
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}

/// Matches grouped by file, in the order files were first seen. The UI renders
/// one collapsible node per entry and shows `matches.len()`.
#[derive(Clone, Debug)]
pub struct SearchFileResult {
    pub path: String,
    pub matches: Vec<SearchHit>,
    pub truncated: bool,
}

pub fn group_hits(hits: &[SearchHit]) -> Vec<SearchFileResult> {
    let mut grouped: Vec<SearchFileResult> = Vec::new();
    for hit in hits {
        match grouped.iter_mut().find(|group| group.path == hit.path) {
            Some(group) => group.matches.push(hit.clone()),
            None => grouped.push(SearchFileResult {
                path: hit.path.clone(),
                matches: vec![hit.clone()],
                truncated: false,
            }),
        }
    }
    grouped
}

#[derive(Clone, Debug)]
pub struct SearchResponse {
    pub hits: Vec<SearchHit>,
    pub truncated: bool,
    pub timed_out: bool,
    pub files_scanned: usize,
    pub files_skipped: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug)]
pub enum SearchError {
    BadRegex(String),
    BadRoot(String),
    Stale(String),
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRegex(error) => write!(f, "invalid regex: {error}"),
            Self::BadRoot(error) => write!(f, "{error}"),
            Self::Stale(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SearchError {}

pub fn search(
    root: impl AsRef<Path>,
    query: &str,
    options: &SearchOptions,
) -> Result<SearchResponse, SearchError> {
    search_cancellable(root, query, options, None)
}

#[derive(Debug, Default)]
pub struct FindResponse {
    pub hits: Vec<cob_fs::FindHit>,
    pub truncated: bool,
    pub timed_out: bool,
}

/// Compatibility API for callers that only need the paths.
pub fn find_files_cancellable(
    root: impl AsRef<Path>,
    query: &str,
    options: &SearchOptions,
    cancel: Option<&cob_fs::Cancellation>,
) -> Result<Vec<cob_fs::FindHit>, SearchError> {
    find_impl(root.as_ref(), query, options, cancel, None).map(|result| result.hits)
}

fn find_impl(
    root: &Path,
    query: &str,
    options: &SearchOptions,
    cancel: Option<&cob_fs::Cancellation>,
    index: Option<&SearchIndex>,
) -> Result<FindResponse, SearchError> {
    let started = Instant::now();
    let query = query.trim();
    if query.is_empty() || cancel.is_some_and(cob_fs::Cancellation::is_cancelled) {
        return Ok(FindResponse::default());
    }
    let root = fs::canonicalize(root).map_err(|error| SearchError::BadRoot(error.to_string()))?;
    let matcher = NameMatcher::new(query, options)?;
    let limit = if options.limit == 0 {
        200
    } else {
        options.limit.min(200)
    };
    let timeout = std::time::Duration::from_millis(options.timeout_ms.clamp(100, 60_000));
    let stop =
        || cancel.is_some_and(cob_fs::Cancellation::is_cancelled) || started.elapsed() >= timeout;
    let mut best = std::collections::BinaryHeap::<(i32, String)>::new();
    let mut truncated = false;
    index::visit(&root, options, index, stop, |path| {
        if let Some(score) = matcher.score(path) {
            if best.len() == limit {
                truncated = true;
                if best
                    .peek()
                    .is_some_and(|(worst, last)| (score, path) >= (*worst, last.as_str()))
                {
                    return true;
                }
                best.pop();
            }
            best.push((score, path.to_owned()));
        }
        true
    });
    let hits = best
        .into_sorted_vec()
        .into_iter()
        .map(|(score, path)| {
            let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
            cob_fs::FindHit {
                path,
                name,
                kind: cob_fs::EntryKind::File,
                score,
            }
        })
        .collect();
    Ok(FindResponse {
        hits,
        truncated,
        timed_out: started.elapsed() >= timeout,
    })
}

/// The search host and the results panel use the same path matcher. Byte
/// ranges are computed only for visible results, never for the whole tree.
pub struct NameMatcher {
    matcher: Regex,
    fuzzy: Option<String>,
    sensitive: bool,
}

impl NameMatcher {
    pub fn new(query: &str, options: &SearchOptions) -> Result<Self, SearchError> {
        let query = query.trim();
        let fuzzy = options.fuzzy
            && !options.regex
            && !options.whole_word
            && query.chars().nth(1).is_some();
        Ok(Self {
            matcher: build_matcher(query, options)?,
            fuzzy: fuzzy.then(|| query.to_owned()),
            sensitive: options.effective_case_sensitive(query),
        })
    }

    fn score(&self, path: &str) -> Option<i32> {
        let name = path.rsplit('/').next().unwrap_or(path);
        file_match_score(&self.matcher, name, path).or_else(|| {
            let query = self.fuzzy.as_deref()?;
            fuzzy_score(query, name, self.sensitive, |_| {}).or_else(|| {
                fuzzy_score(query, path, self.sensitive, |_| {}).map(|score| score + 200_000)
            })
        })
    }

    /// Sorted UTF-8 byte ranges in the workspace-relative path.
    pub fn highlights(&self, path: &str) -> Vec<std::ops::Range<usize>> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let offset = path.len() - name.len();
        let mut ranges = Vec::new();
        if self.matcher.is_match(path) {
            ranges.extend(
                self.matcher
                    .find_iter(path)
                    .filter(|m| !m.is_empty())
                    .map(|m| m.range()),
            );
        } else if self.matcher.is_match(name) {
            ranges.extend(
                self.matcher
                    .find_iter(name)
                    .filter(|m| !m.is_empty())
                    .map(|m| offset + m.start()..offset + m.end()),
            );
        } else if let Some(query) = self.fuzzy.as_deref() {
            if fuzzy_score(query, name, self.sensitive, |r| {
                ranges.push(offset + r.start..offset + r.end)
            })
            .is_none()
            {
                ranges.clear();
                if fuzzy_score(query, path, self.sensitive, |r| ranges.push(r)).is_none() {
                    ranges.clear();
                }
            }
        }
        ranges
    }
}

// Keep literal hits first. Reward adjacent characters and word starts such
// as the S and M in SearchModel, search_model and src/model.
fn fuzzy_score(
    query: &str,
    path: &str,
    sensitive: bool,
    mut emit: impl FnMut(std::ops::Range<usize>),
) -> Option<i32> {
    let mut needle = query.chars();
    let mut want = needle.next()?;
    let mut previous = None;
    let mut skipped = 0;
    let mut penalty = 0;
    for (i, c) in path.char_indices() {
        if c == want
            || (!sensitive
                && (c.eq_ignore_ascii_case(&want)
                    || (!c.is_ascii() || !want.is_ascii())
                        && c.to_lowercase().eq(want.to_lowercase())))
        {
            emit(i..i + c.len_utf8());
            let boundary = previous.is_none_or(|p: char| {
                !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase())
            });
            penalty += skipped.min(100) + if skipped != 0 && !boundary { 32 } else { 0 };
            let Some(next) = needle.next() else {
                return Some(110_000 + penalty.min(90_000) + path.len().min(999) as i32);
            };
            want = next;
            skipped = 0;
        } else {
            skipped += 1;
        }
        previous = Some(c);
    }
    None
}

/// [`search`] with cooperative cancellation.
///
/// The SEARCH panel flips the flag as soon as the query changes; the walker
/// then stops between two entries instead of running to its timeout while the
/// next query already started.
pub fn search_cancellable(
    root: impl AsRef<Path>,
    query: &str,
    options: &SearchOptions,
    cancel: Option<&cob_fs::Cancellation>,
) -> Result<SearchResponse, SearchError> {
    search_impl(root.as_ref(), query, options, cancel, None)
}

fn search_impl(
    root: &Path,
    query: &str,
    options: &SearchOptions,
    cancel: Option<&cob_fs::Cancellation>,
    index: Option<&SearchIndex>,
) -> Result<SearchResponse, SearchError> {
    let started = Instant::now();
    let mut response = SearchResponse {
        hits: Vec::new(),
        truncated: false,
        timed_out: false,
        files_scanned: 0,
        files_skipped: 0,
        elapsed_ms: 0,
    };
    if query.trim().is_empty() || cancel.is_some_and(cob_fs::Cancellation::is_cancelled) {
        return Ok(response);
    }
    let root = fs::canonicalize(root).map_err(|error| SearchError::BadRoot(error.to_string()))?;
    let matcher = build_matcher(query, options)?;
    let limit = if options.limit == 0 {
        usize::MAX
    } else {
        options.limit.min(20_000)
    };
    let timeout = std::time::Duration::from_millis(options.timeout_ms.clamp(100, 60_000));
    let stop =
        || cancel.is_some_and(cob_fs::Cancellation::is_cancelled) || started.elapsed() >= timeout;
    let filter = if index.is_some() {
        index::Filter::new(
            &search_pattern(query, options),
            !options.effective_case_sensitive(query),
            options.multiline,
        )
    } else {
        index::Filter::default()
    };
    index::visit_content(&root, options, index, &filter, stop, |path, source| {
        if response.files_scanned >= options.max_files {
            response.truncated = true;
            return false;
        }
        let text = match source {
            index::Source::Skip => {
                response.files_skipped += 1;
                return true;
            }
            index::Source::Rejected => {
                response.files_scanned += 1;
                return true;
            }
            index::Source::Text(text) => text,
        };
        response.files_scanned += 1;
        // A literal absent from the entire buffer cannot occur on a line.
        // Regex anchors and whole-word assertions still use line semantics.
        if !options.regex && !options.whole_word && !matcher.is_match(&text) {
            return true;
        }
        let lines: Vec<&str> = if options.multiline || options.context_lines > 0 {
            text.split('\n').collect()
        } else {
            Vec::new()
        };
        let context = options.context_lines.min(20);

        if options.multiline {
            // Multiline regexes are matched against the whole file. The byte
            // offsets map back to 1-based lines and columns for the UI.
            for matched in matcher.find_iter(&text) {
                if stop() {
                    return false;
                }
                if response.hits.len() >= limit {
                    response.truncated = true;
                    break;
                }
                let (line_index, column) = line_column_at(&text, matched.start());
                let (end_line_index, _) = line_column_at(
                    &text,
                    text.floor_char_boundary(matched.end().saturating_sub(1).max(matched.start())),
                );
                let line = lines
                    .get(line_index)
                    .map(|line| line.strip_suffix('\r').unwrap_or(line))
                    .unwrap_or("");
                let line_start = text[..matched.start()]
                    .rfind('\n')
                    .map(|index| index + 1)
                    .unwrap_or(0);
                let local_start = matched.start().saturating_sub(line_start);
                let local_len =
                    (matched.end() - matched.start()).min(line.len().saturating_sub(local_start));
                let (preview, match_start, match_len) =
                    preview_window(line, local_start.min(line.len()), local_len);
                response.hits.push(SearchHit {
                    path: path.to_owned(),
                    line: line_index + 1,
                    column,
                    preview,
                    match_start,
                    match_len,
                    start: matched.start(),
                    end: matched.end(),
                    context_before: context_lines(&lines, line_index, context, true),
                    context_after: context_lines(&lines, end_line_index, context, false),
                });
            }
        } else {
            let mut line_offset = 0usize;
            for (line_index, raw_line) in text.split('\n').enumerate() {
                if stop() {
                    return false;
                }
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                for matched in matcher.find_iter(line) {
                    if stop() {
                        return false;
                    }
                    if response.hits.len() >= limit {
                        response.truncated = true;
                        break;
                    }
                    let (preview, match_start, match_len) =
                        preview_window(line, matched.start(), matched.end() - matched.start());
                    response.hits.push(SearchHit {
                        path: path.to_owned(),
                        line: line_index + 1,
                        column: line[..matched.start()].chars().count() + 1,
                        preview,
                        match_start,
                        match_len,
                        start: line_offset + matched.start(),
                        end: line_offset + matched.end(),
                        context_before: context_lines(&lines, line_index, context, true),
                        context_after: context_lines(&lines, line_index, context, false),
                    });
                }
                line_offset += raw_line.len() + 1;
                if response.truncated {
                    break;
                }
            }
        }
        !response.truncated
    });
    response.timed_out = started.elapsed() >= timeout;
    response.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(response)
}

fn build_walker(root: &Path, options: &SearchOptions) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(!options.hidden)
        .ignore(options.use_gitignore)
        .git_ignore(options.use_gitignore)
        .git_global(false)
        .git_exclude(options.use_gitignore)
        .parents(false)
        .require_git(false)
        .ignore_case_insensitive(cfg!(windows))
        .follow_links(false);
    builder.filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let name = entry.file_name().to_string_lossy();
        if entry.file_type().is_some_and(|kind| kind.is_dir()) {
            let name = name.as_ref();
            if VCS_DIRS.contains(&name) {
                return false;
            }
            if IGNORE_DIRS.iter().any(|ignored| *ignored == name) {
                return false;
            }
        }
        true
    });
    if !options.include.is_empty() || !options.exclude.is_empty() {
        let mut overrides = ignore::overrides::OverrideBuilder::new(root);
        // `ignore` treats a plain pattern as a whitelist and a leading `!` as
        // an exclusion. Includes must be added first so a later exclude wins.
        for pattern in &options.include {
            for expanded in expand_search_glob(pattern) {
                let _ = overrides.add(&expanded);
            }
        }
        for pattern in &options.exclude {
            for expanded in expand_search_glob(pattern) {
                let _ = overrides.add(&format!("!{expanded}"));
            }
        }
        if let Ok(overrides) = overrides.build() {
            builder.overrides(overrides);
        }
    }
    builder
}

/// Expand a VS Code search glob the way `QueryBuilder` does: `foo` becomes
/// `**/foo/**` and `**/foo`, `.js` becomes `*.js`, and an existing glob with a
/// slash or leading `**` is kept. Paths in includes are workspace-relative.
fn expand_search_glob(pattern: &str) -> Vec<String> {
    let pattern = pattern.trim().replace('\\', "/");
    if pattern.is_empty() {
        return Vec::new();
    }
    let pattern = pattern.strip_prefix("./").unwrap_or(&pattern).to_string();
    if pattern.contains('/') || pattern.starts_with("**") {
        return vec![pattern];
    }
    if pattern.starts_with("*.") {
        return vec![format!("**/{pattern}")];
    }
    if pattern.starts_with('.') {
        return vec![format!("**/*{pattern}")];
    }
    vec![format!("**/{pattern}/**"), format!("**/{pattern}")]
}

fn line_column_at(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count();
    let column = before
        .rsplit('\n')
        .next()
        .map(|line| line.chars().count() + 1)
        .unwrap_or(1);
    (line, column)
}

fn context_lines(lines: &[&str], line_index: usize, count: usize, before: bool) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let strip = |line: &str| line.strip_suffix('\r').unwrap_or(line).to_string();
    if before {
        let start = line_index.saturating_sub(count);
        lines[start..line_index]
            .iter()
            .map(|line| strip(line))
            .collect()
    } else {
        let end = (line_index + 1 + count).min(lines.len());
        lines[(line_index + 1).min(lines.len())..end]
            .iter()
            .map(|line| strip(line))
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ReplaceOutcome {
    pub changed_paths: Vec<String>,
    pub replacements: usize,
    pub files_skipped: usize,
    pub truncated: bool,
    pub timed_out: bool,
    pub errors: Vec<String>,
    /// Original content of each changed file, for a one-step undo. Encoding
    /// and line endings are kept so undo does not rewrite a UTF-16/CRLF file
    /// as UTF-8/LF.
    pub previous: Vec<ReplacePrevious>,
}

#[derive(Clone, Debug)]
pub struct ReplacePrevious {
    pub path: String,
    pub text: String,
    pub encoding: cob_fs::TextEncoding,
    pub eol: cob_fs::LineEnding,
}

/// Replace every match below `root`, honoring the same ignore rules as
/// [`search`]. The desktop layer reloads affected editors afterwards.
pub fn replace_all(
    root: impl AsRef<Path>,
    query: &str,
    replacement: &str,
    options: &SearchOptions,
) -> Result<ReplaceOutcome, SearchError> {
    let started = Instant::now();
    if query.trim().is_empty() {
        return Ok(ReplaceOutcome::default());
    }
    let root =
        fs::canonicalize(root.as_ref()).map_err(|error| SearchError::BadRoot(error.to_string()))?;
    let matcher = build_matcher(query, options)?;
    let timeout = std::time::Duration::from_millis(options.timeout_ms.clamp(100, 60_000));
    let mut outcome = ReplaceOutcome::default();
    let mut scanned = 0usize;

    for entry in build_walker(&root, options).build().flatten() {
        if started.elapsed() >= timeout {
            outcome.timed_out = true;
            break;
        }
        if scanned >= options.max_files {
            outcome.truncated = true;
            break;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        scanned += 1;
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            outcome.files_skipped += 1;
            continue;
        };
        if metadata.len() > MAX_FILE_BYTES {
            outcome.files_skipped += 1;
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            outcome.files_skipped += 1;
            continue;
        };
        if is_binary(&bytes) {
            outcome.files_skipped += 1;
            continue;
        }
        let encoding = cob_fs::detect_encoding(&bytes);
        let eol = cob_fs::detect_eol(&bytes, encoding);
        let text = cob_fs::decode_text(&bytes, encoding);
        if !matcher.is_match(&text) {
            continue;
        }
        let (replaced, count) = replace_with_options(&text, &matcher, replacement, options);
        let encoded = cob_fs::encode_text(&replaced, encoding, eol);
        if let Err(error) = fs::write(path, encoded) {
            outcome.errors.push(format!("{}: {error}", path.display()));
            continue;
        }
        outcome.replacements += count;
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        outcome.previous.push(ReplacePrevious {
            path: relative.clone(),
            text,
            encoding,
            eol,
        });
        outcome.changed_paths.push(relative);
    }
    Ok(outcome)
}

/// Replace one previously returned match. The byte range is revalidated, so a
/// stale search result cannot overwrite unrelated text.
pub fn replace_at(
    text: &str,
    start: usize,
    end: usize,
    query: &str,
    replacement: &str,
    options: &SearchOptions,
) -> Result<String, SearchError> {
    let matcher = build_matcher(query, options)?;
    let matched = matcher
        .find_at(text, start)
        .filter(|matched| matched.start() == start && matched.end() == end)
        .ok_or_else(|| SearchError::Stale("the match moved; run the search again".to_string()))?;
    let original = &text[start..end];
    let expanded = if options.regex {
        let captures = matcher
            .captures_at(text, matched.start())
            .filter(|captures| {
                captures
                    .get(0)
                    .is_some_and(|whole| whole.start() == start && whole.end() == end)
            })
            .ok_or_else(|| {
                SearchError::Stale("the match moved; run the search again".to_string())
            })?;
        let mut expanded = String::new();
        captures.expand(replacement, &mut expanded);
        expanded
    } else {
        replacement.to_string()
    };
    let replacement = apply_replacement_case(original, &expanded, options.preserve_case);
    let mut output = text.to_string();
    output.replace_range(start..end, &replacement);
    Ok(output)
}

/// First match range in `text`, for callers that have a line preview but not a
/// byte offset (remote grep results).
pub fn find_first_match(
    text: &str,
    query: &str,
    options: &SearchOptions,
) -> Result<Option<(usize, usize)>, SearchError> {
    if query.trim().is_empty() {
        return Ok(None);
    }
    let matcher = build_matcher(query, options)?;
    Ok(matcher
        .find(text)
        .map(|matched| (matched.start(), matched.end())))
}

/// Replace every match in an in-memory buffer. Used by the editor's
/// find/replace bar so regex captures and preserve case behave exactly like
/// workspace-wide Replace All.
pub fn replace_all_in_text(
    text: &str,
    query: &str,
    replacement: &str,
    options: &SearchOptions,
) -> Result<(String, usize), SearchError> {
    if query.trim().is_empty() {
        return Ok((text.to_string(), 0));
    }
    let matcher = build_matcher(query, options)?;
    Ok(replace_with_options(text, &matcher, replacement, options))
}

/// Validate locally before sending a query to the workspace host.
pub fn validate_query(query: &str, options: &SearchOptions) -> Result<(), SearchError> {
    if query.trim().is_empty() {
        return Ok(());
    }
    build_matcher(query, options).map(|_| ())
}

/// Validate a query that will run on the remote host through `grep -E`.
///
/// The Rust `regex` crate accepts syntax that POSIX ERE does not (for example
/// `\d`, `(?:...)`, `(?i)` and lazy quantifiers). Those queries used to pass
/// local validation and then either match different text or fail inside grep,
/// which the pipeline masked as zero hits. Reject them with an explicit error
/// so both backends agree on what the query means.
pub fn validate_remote_query(query: &str, options: &SearchOptions) -> Result<(), SearchError> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(());
    }
    build_matcher(query, options)?;
    if options.regex {
        validate_posix_ere(query).map_err(SearchError::BadRegex)?;
    }
    Ok(())
}

/// Reject regex syntax that Rust accepts but POSIX ERE (and GNU `grep -E`)
/// does not support, or interprets differently.
fn validate_posix_ere(query: &str) -> Result<(), String> {
    let chars: Vec<char> = query.chars().collect();
    let mut index = 0usize;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let Some(&next) = chars.get(index + 1) else {
                return Err("dangling backslash at the end of the expression".to_string());
            };
            if next.is_ascii_alphanumeric() {
                return Err(format!(
                    "POSIX ERE (grep -E) does not support the escape \\{next}; use a POSIX class such as [0-9] or [[:space:]]"
                ));
            }
            index += 2;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            index += 1;
            continue;
        }
        match ch {
            '[' => {
                in_class = true;
                index += 1;
                // `^` right after `[` negates the class and a leading `]` is
                // a literal member, so neither closes the class.
                if chars.get(index) == Some(&'^') {
                    index += 1;
                }
                if chars.get(index) == Some(&']') {
                    index += 1;
                }
                continue;
            }
            '(' => {
                if chars.get(index + 1) == Some(&'?') {
                    return Err(
                        "POSIX ERE (grep -E) does not support (?...) groups or inline flags"
                            .to_string(),
                    );
                }
            }
            '*' | '+' | '?' => {
                if chars.get(index + 1) == Some(&'?') {
                    return Err(format!(
                        "POSIX ERE (grep -E) does not support the lazy quantifier {ch}?"
                    ));
                }
            }
            '}' => {
                if chars.get(index + 1) == Some(&'?') {
                    return Err(
                        "POSIX ERE (grep -E) does not support lazy {m,n}? quantifiers".to_string(),
                    );
                }
            }
            _ => {}
        }
        index += 1;
    }
    Ok(())
}

fn replace_with_options(
    text: &str,
    matcher: &Regex,
    replacement: &str,
    options: &SearchOptions,
) -> (String, usize) {
    let mut output = String::with_capacity(text.len());
    let mut last = 0;
    let mut count = 0;
    for captures in matcher.captures_iter(text) {
        let Some(whole) = captures.get(0) else {
            continue;
        };
        output.push_str(&text[last..whole.start()]);
        let expanded = if options.regex {
            let mut expanded = String::new();
            captures.expand(replacement, &mut expanded);
            expanded
        } else {
            replacement.to_string()
        };
        output.push_str(&apply_replacement_case(
            whole.as_str(),
            &expanded,
            options.preserve_case,
        ));
        last = whole.end();
        count += 1;
    }
    output.push_str(&text[last..]);
    (output, count)
}

/// Apply `\n`, `\t`, `\u`, `\l`, `\U`, `\L`, `\E` and `\\` the way VS Code's
/// `ReplacePattern` does.
fn expand_case_escapes(replacement: &str) -> (String, bool) {
    let mut output = String::with_capacity(replacement.len());
    let mut chars = replacement.chars().peekable();
    let mut mode: Option<bool> = None;
    let mut explicit = false;
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            match mode {
                Some(true) => output.extend(ch.to_uppercase()),
                Some(false) => output.extend(ch.to_lowercase()),
                None => output.push(ch),
            }
            continue;
        }
        let Some(escaped) = chars.next() else {
            output.push('\\');
            break;
        };
        match escaped {
            'n' => output.push('\n'),
            't' => output.push('\t'),
            '\\' => output.push('\\'),
            'u' => {
                explicit = true;
                if let Some(next) = chars.next() {
                    output.extend(next.to_uppercase());
                }
            }
            'l' => {
                explicit = true;
                if let Some(next) = chars.next() {
                    output.extend(next.to_lowercase());
                }
            }
            'U' => {
                explicit = true;
                mode = Some(true);
            }
            'L' => {
                explicit = true;
                mode = Some(false);
            }
            'E' => {
                explicit = true;
                mode = None;
            }
            other => output.push(other),
        }
    }
    (output, explicit)
}

fn apply_replacement_case(original: &str, replacement: &str, preserve: bool) -> String {
    let (expanded, explicit) = expand_case_escapes(replacement);
    if !preserve || explicit || original.is_empty() {
        return expanded;
    }
    if original.chars().all(|ch| !ch.is_lowercase()) {
        if original.chars().any(char::is_uppercase) {
            return expanded.to_uppercase();
        }
        return expanded;
    }
    if original.chars().all(|ch| !ch.is_uppercase()) {
        return expanded.to_lowercase();
    }
    let mut chars = original.chars();
    let first = chars.next().unwrap_or_default();
    if first.is_uppercase() && chars.all(|ch| !ch.is_uppercase()) {
        let mut output = String::with_capacity(expanded.len());
        let mut inner = expanded.chars();
        if let Some(first) = inner.next() {
            output.extend(first.to_uppercase());
            output.extend(inner);
        }
        return output;
    }
    expanded
}

fn search_pattern(query: &str, options: &SearchOptions) -> String {
    let pattern = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    if options.whole_word {
        format!(r"\b(?:{pattern})\b")
    } else {
        pattern
    }
}

fn build_matcher(query: &str, options: &SearchOptions) -> Result<Regex, SearchError> {
    RegexBuilder::new(&search_pattern(query, options))
        .case_insensitive(!options.effective_case_sensitive(query))
        .dot_matches_new_line(options.multiline)
        .size_limit(2 * 1024 * 1024)
        .build()
        .map_err(|error| SearchError::BadRegex(error.to_string()))
}

/// Prefer the final component. Anchored regexes can match either the file
/// name itself or the full workspace-relative path.
pub(crate) fn file_match_score(matcher: &Regex, name: &str, path: &str) -> Option<i32> {
    let rank = if let Some(matched) = matcher.find(name) {
        if matched.start() == 0 && matched.end() == name.len() {
            0
        } else if matched.start() == 0 {
            1
        } else {
            2
        }
    } else {
        let path_match = matcher.find(path)?;
        if path_match.start() == 0 && path_match.end() == path.len() {
            3
        } else {
            100
        }
    };
    Some(rank * 1000 + path.len().min(999) as i32)
}

fn preview_window(line: &str, start: usize, len: usize) -> (String, usize, usize) {
    // Keep previews bounded even for a regex matching an entire minified file.
    // The editor uses the full byte range; the preview reports character indices.
    let visible = line[start..start + len].chars().take(PREVIEW_CHARS).count();
    let before = (PREVIEW_CHARS - visible) / 2;
    let from = line[..start]
        .char_indices()
        .rev()
        .nth(before)
        .map_or(0, |(i, c)| i + c.len_utf8());
    let after = line[start + len..]
        .chars()
        .take(before)
        .map(char::len_utf8)
        .sum::<usize>();
    let to = line[from..start + len + after]
        .char_indices()
        .nth(PREVIEW_CHARS)
        .map_or(start + len + after, |(i, _)| from + i);
    (
        line[from..to].to_owned(),
        line[from..start].chars().count(),
        visible,
    )
}

fn is_binary(bytes: &[u8]) -> bool {
    let encoding = cob_fs::detect_encoding(bytes);
    match encoding {
        cob_fs::TextEncoding::Utf8 | cob_fs::TextEncoding::Utf8Bom => looks_binary(bytes),
        cob_fs::TextEncoding::Utf16Le | cob_fs::TextEncoding::Utf16Be => {
            looks_binary(cob_fs::decode_text(bytes, encoding).as_bytes())
        }
    }
}

fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.iter().any(|byte| *byte == 0) {
        return true;
    }
    if bytes.is_empty() {
        return false;
    }
    let control = bytes
        .iter()
        .filter(|byte| **byte < 0x09 || (**byte > 0x0d && **byte < 0x20))
        .count();
    control * 100 / bytes.len() > 10
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cob-search-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_cancelled_content_walk_stops_before_scanning() {
        let cancel = cob_fs::Cancellation::new();
        cancel.cancel();
        let response = search_cancellable(
            env!("CARGO_MANIFEST_DIR"),
            "fn",
            &SearchOptions::default(),
            Some(&cancel),
        )
        .expect("search");
        assert!(response.hits.is_empty());
        assert_eq!(response.files_scanned, 0);
    }

    #[test]
    fn literal_case_and_regex() {
        let root = temp_dir("literal");
        fs::write(root.join("a.txt"), "Hello world\nsecond hello\n").unwrap();
        let response = search(&root, "hello", &SearchOptions::default()).unwrap();
        assert_eq!(response.hits.len(), 2);
        assert_eq!(response.hits[0].line, 1);

        let mut options = SearchOptions::default();
        options.case_sensitive = true;
        let response = search(&root, "hello", &options).unwrap();
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].line, 2);

        let mut options = SearchOptions::default();
        options.regex = true;
        let response = search(&root, r"h\w+", &options).unwrap();
        assert_eq!(response.hits.len(), 2);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn content_search_never_matches_file_names_or_unrelated_paths() {
        let root = temp_dir("content-only");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/pvuser.py"), "unrelated\n").unwrap();
        fs::write(
            root.join("src/HVGPV-regressionTest-basic-precommit"),
            "unrelated\n",
        )
        .unwrap();
        fs::write(root.join("src/notes.txt"), "let user = pvuser;\n").unwrap();
        let options = SearchOptions {
            use_gitignore: false,
            ..SearchOptions::default()
        };

        let response = search(&root, "pvuser", &options).unwrap();

        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].path, "src/notes.txt");
        assert_eq!(response.hits[0].preview, "let user = pvuser;");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_name_search_honors_case_whole_word_and_regex() {
        let root = temp_dir("name-options");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/pvuser.py"), "").unwrap();
        fs::write(root.join("src/my_pvuser_notes.txt"), "").unwrap();
        fs::write(root.join("src/PVUSER.md"), "").unwrap();
        fs::write(root.join("src/HVGPV-regressionTest-basic-precommit"), "").unwrap();

        let options = SearchOptions {
            limit: 20,
            timeout_ms: 5000,
            ..SearchOptions::default()
        };
        let names = |options: &SearchOptions, query: &str| {
            find_files_cancellable(&root, query, options, None)
                .unwrap()
                .into_iter()
                .map(|hit| hit.path)
                .collect::<Vec<_>>()
        };

        let hits = names(&options, "pvuser");
        assert!(hits.iter().any(|path| path == "src/pvuser.py"));
        assert!(hits.iter().any(|path| path == "src/my_pvuser_notes.txt"));
        assert!(hits.iter().any(|path| path == "src/PVUSER.md"));
        assert!(
            hits.iter()
                .all(|path| !path.contains("HVGPV-regressionTest-basic-precommit"))
        );

        let options = SearchOptions {
            whole_word: true,
            ..options
        };
        let mut hits = names(&options, "pvuser");
        hits.sort();
        assert_eq!(hits, vec!["src/PVUSER.md", "src/pvuser.py"]);

        let options = SearchOptions {
            whole_word: false,
            case_sensitive: true,
            ..options
        };
        assert_eq!(names(&options, "PVUSER"), vec!["src/PVUSER.md"]);

        let options = SearchOptions {
            case_sensitive: false,
            regex: true,
            ..options
        };
        assert_eq!(names(&options, r"^src/pvuser\.py$"), vec!["src/pvuser.py"]);
        assert!(validate_query("(", &options).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hidden_option_includes_hidden_entries_but_never_vcs_metadata() {
        let root = temp_dir("hidden");
        fs::create_dir_all(root.join(".github/workflows")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join(".github/workflows/ci.yml"), "needle").unwrap();
        fs::write(root.join(".env"), "needle").unwrap();
        fs::write(root.join(".git/config"), "needle").unwrap();
        fs::write(root.join("node_modules/x.txt"), "needle").unwrap();
        let options = SearchOptions {
            hidden: true,
            ..SearchOptions::default()
        };
        let mut paths: Vec<String> = search(&root, "needle", &options)
            .unwrap()
            .hits
            .into_iter()
            .map(|hit| hit.path)
            .collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![".env".to_string(), ".github/workflows/ci.yml".to_string(),]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ignores_hidden_and_binary() {
        let root = temp_dir("ignore");
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join("node_modules/x.txt"), "needle").unwrap();
        fs::write(root.join(".hidden"), "needle").unwrap();
        fs::write(root.join("bin.dat"), [0u8, 1, 2]).unwrap();
        fs::write(root.join("ok.txt"), "needle").unwrap();
        let response = search(&root, "needle", &SearchOptions::default()).unwrap();
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].path, "ok.txt");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn gitignore_and_settings_excludes_filter_content_search() {
        let root = temp_dir("gitignore");
        fs::create_dir_all(root.join("skip")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\nskip/\n").unwrap();
        fs::write(root.join("debug.log"), "needle").unwrap();
        fs::write(root.join("keep.txt"), "needle").unwrap();
        fs::write(root.join("skip/inside.txt"), "needle").unwrap();
        let response = search(&root, "needle", &SearchOptions::default()).unwrap();
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].path, "keep.txt");

        let mut options = SearchOptions::default();
        options.exclude = vec!["keep.txt".to_string()];
        let response = search(&root, "needle", &options).unwrap();
        assert!(response.hits.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn whole_word_and_replace_all_respect_ignore_rules() {
        let root = temp_dir("replace");
        fs::write(root.join(".gitignore"), "skip/\n").unwrap();
        fs::create_dir_all(root.join("skip")).unwrap();
        fs::write(root.join("a.txt"), "cat concatenate cat\n").unwrap();
        fs::write(root.join("skip/b.txt"), "cat\n").unwrap();

        let mut options = SearchOptions::default();
        options.whole_word = true;
        let response = search(&root, "cat", &options).unwrap();
        assert_eq!(response.hits.len(), 2);

        let outcome = replace_all(&root, "cat", "dog", &options).unwrap();
        assert_eq!(outcome.replacements, 2);
        assert_eq!(outcome.changed_paths, vec!["a.txt"]);
        assert_eq!(
            fs::read_to_string(root.join("a.txt")).unwrap(),
            "dog concatenate dog\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("skip/b.txt")).unwrap(),
            "cat\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn replace_at_uses_absolute_offsets_and_rejects_stale_ranges() {
        let root = temp_dir("replace-one");
        fs::write(root.join("a.txt"), "cat\ncat dog\n").unwrap();
        let options = SearchOptions::default();
        let response = search(&root, "cat", &options).unwrap();
        let hit = &response.hits[1];
        assert_eq!(hit.line, 2);
        assert_eq!((hit.start, hit.end), (4, 7));
        let updated =
            replace_at("cat\ncat dog\n", hit.start, hit.end, "cat", "dog", &options).unwrap();
        assert_eq!(updated, "cat\ndog dog\n");
        assert!(matches!(
            replace_at("cat\ncat dog\n", 0, 1, "cat", "dog", &options),
            Err(SearchError::Stale(_))
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn include_globs_restrict_matches() {
        let root = temp_dir("include");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.rs"), "needle\n").unwrap();
        fs::write(root.join("src/b.txt"), "needle\n").unwrap();
        let mut options = SearchOptions::default();
        options.include = vec!["*.rs".to_string()];
        let response = search(&root, "needle", &options).unwrap();
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].path, "src/a.rs");

        options.include = vec!["src".to_string()];
        let response = search(&root, "needle", &options).unwrap();
        assert_eq!(response.hits.len(), 2);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn smart_case_only_folds_lowercase_queries() {
        let root = temp_dir("smart-case");
        fs::write(root.join("a.txt"), "Hello\nhello\n").unwrap();
        let mut options = SearchOptions {
            smart_case: true,
            ..SearchOptions::default()
        };
        assert_eq!(search(&root, "hello", &options).unwrap().hits.len(), 2);
        assert_eq!(search(&root, "Hello", &options).unwrap().hits.len(), 1);
        options.case_sensitive = true;
        assert_eq!(search(&root, "hello", &options).unwrap().hits.len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn multiline_regex_and_context_lines() {
        let root = temp_dir("multiline");
        fs::write(root.join("a.txt"), "before\nstart\nmiddle\nend\nafter\n").unwrap();
        let options = SearchOptions {
            regex: true,
            multiline: true,
            context_lines: 1,
            ..SearchOptions::default()
        };
        let response = search(&root, r"start\nmiddle", &options).unwrap();
        assert_eq!(response.hits.len(), 1);
        let hit = &response.hits[0];
        assert_eq!(hit.line, 2);
        assert_eq!(hit.context_before, vec!["before".to_string()]);
        assert_eq!(hit.context_after, vec!["end".to_string()]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn preserve_case_applies_blum_style_patterns() {
        let root = temp_dir("preserve");
        fs::write(root.join("a.txt"), "FOO foo Foo\n").unwrap();
        let options = SearchOptions {
            preserve_case: true,
            ..SearchOptions::default()
        };
        let outcome = replace_all(&root, "foo", "bar", &options).unwrap();
        assert_eq!(outcome.replacements, 3);
        assert_eq!(
            fs::read_to_string(root.join("a.txt")).unwrap(),
            "BAR bar Bar\n"
        );

        let updated = replace_at("FOO", 0, 3, "foo", "bar", &options).unwrap();
        assert_eq!(updated, "BAR");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn regex_capture_and_case_escapes_expand() {
        let root = temp_dir("captures");
        fs::write(root.join("a.txt"), "first second\n").unwrap();
        let mut options = SearchOptions {
            regex: true,
            ..SearchOptions::default()
        };
        replace_all(&root, r"(\w+) (\w+)", "$2 $1", &options).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("a.txt")).unwrap(),
            "second first\n"
        );

        options.regex = false;
        let outcome = replace_all(&root, "second", r"\uword", &options).unwrap();
        assert_eq!(outcome.replacements, 1);
        assert_eq!(
            fs::read_to_string(root.join("a.txt")).unwrap(),
            "Word first\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn offsets_match_the_normalized_editor_buffer() {
        let root = temp_dir("normalized-offsets");
        fs::write(root.join("a.txt"), "one\r\ncat\r\n").unwrap();
        let response = search(&root, "cat", &SearchOptions::default()).unwrap();
        assert_eq!(response.hits.len(), 1);
        // The editor buffer is "one\ncat\n"; the match starts at byte 4.
        assert_eq!((response.hits[0].start, response.hits[0].end), (4, 7));
        let updated = replace_at(
            "one\ncat\n",
            response.hits[0].start,
            response.hits[0].end,
            "cat",
            "dog",
            &SearchOptions::default(),
        )
        .unwrap();
        assert_eq!(updated, "one\ndog\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn searches_utf16_text_files() {
        let root = temp_dir("utf16-search");
        let mut raw = vec![0xFF, 0xFE];
        for unit in "hello needle".encode_utf16() {
            raw.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(root.join("wide.txt"), raw).unwrap();
        let response = search(&root, "needle", &SearchOptions::default()).unwrap();
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].path, "wide.txt");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn replace_all_preserves_encoding_and_line_endings() {
        let root = temp_dir("replace-encoding");
        let raw = b"\xEF\xBB\xBFcat\r\ncat\r\n";
        fs::write(root.join("a.txt"), raw).unwrap();
        let options = SearchOptions::default();
        let outcome = replace_all(&root, "cat", "dog", &options).unwrap();
        assert_eq!(outcome.replacements, 2);
        assert_eq!(
            fs::read(root.join("a.txt")).unwrap(),
            b"\xEF\xBB\xBFdog\r\ndog\r\n"
        );
        let previous = &outcome.previous[0];
        assert_eq!(previous.encoding, cob_fs::TextEncoding::Utf8Bom);
        assert_eq!(previous.eol, cob_fs::LineEnding::Crlf);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn groups_hits_by_file_in_first_seen_order() {
        let root = temp_dir("group");
        fs::write(root.join("b.txt"), "x\nx\n").unwrap();
        fs::write(root.join("a.txt"), "x\n").unwrap();
        let response = search(&root, "x", &SearchOptions::default()).unwrap();
        let groups = group_hits(&response.hits);
        assert_eq!(groups.len(), 2);
        let b = groups.iter().find(|group| group.path == "b.txt").unwrap();
        assert_eq!(b.matches.len(), 2);
        let a = groups.iter().find(|group| group.path == "a.txt").unwrap();
        assert_eq!(a.matches.len(), 1);
        // Matches keep their within-file order and every hit appears once.
        assert_eq!(
            groups
                .iter()
                .map(|group| group.matches.len())
                .sum::<usize>(),
            response.hits.len()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_regex_is_reported() {
        let root = temp_dir("bad-regex");
        let mut options = SearchOptions::default();
        options.regex = true;
        assert!(matches!(
            search(&root, "(", &options),
            Err(SearchError::BadRegex(_))
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remote_regex_validation_matches_the_grep_ere_dialect() {
        let regex = SearchOptions {
            regex: true,
            ..SearchOptions::default()
        };
        for query in [
            "[0-9]+",
            r"^src/.*\.rs$",
            r"foo\.bar",
            "[[:space:]]+",
            r"a\|b",
        ] {
            assert!(
                validate_remote_query(query, &regex).is_ok(),
                "{query} should be valid POSIX ERE"
            );
        }
        for query in [r"\d+", r"\w+", r"(?:foo)", r"(?i)foo", r"foo+?", r"a{1,2}?"] {
            let error = validate_remote_query(query, &regex)
                .expect_err("Rust-only syntax must be rejected before reaching grep");
            assert!(matches!(error, SearchError::BadRegex(_)));
        }
        // Literal mode searches the backslash as text and is always allowed.
        let literal = SearchOptions::default();
        assert!(validate_remote_query(r"\d+", &literal).is_ok());
    }

    #[test]
    fn limit_is_capped() {
        let root = temp_dir("limit");
        fs::write(root.join("a.txt"), "x\nx\nx\nx\n").unwrap();
        let mut options = SearchOptions::default();
        options.limit = 2;
        let response = search(&root, "x", &options).unwrap();
        assert_eq!(response.hits.len(), 2);
        assert!(response.truncated);
        let _ = fs::remove_dir_all(root);
    }
}
