//! Workspace-scoped content search with literal/regex modes and hard caps.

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
    ".idea",
    ".vscode",
];
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const PREVIEW_CHARS: usize = 240;

#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_word: bool,
    pub hidden: bool,
    pub limit: usize,
    pub timeout_ms: u64,
    pub max_files: usize,
    /// Extra gitignore-style exclude globs supplied by settings.
    pub exclude: Vec<String>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            regex: false,
            whole_word: false,
            hidden: false,
            limit: 100,
            timeout_ms: 2000,
            max_files: 5000,
            exclude: Vec::new(),
        }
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
    let started = Instant::now();
    let query = query.trim();
    let mut response = SearchResponse {
        hits: Vec::new(),
        truncated: false,
        timed_out: false,
        files_scanned: 0,
        files_skipped: 0,
        elapsed_ms: 0,
    };
    if query.is_empty() {
        return Ok(response);
    }
    let root =
        fs::canonicalize(root.as_ref()).map_err(|error| SearchError::BadRoot(error.to_string()))?;
    let matcher = build_matcher(query, options)?;
    let limit = options.limit.clamp(1, 200);
    let timeout = std::time::Duration::from_millis(options.timeout_ms.clamp(100, 10_000));
    let builder = build_walker(&root, options);
    for entry in builder.build().flatten() {
        if started.elapsed() >= timeout {
            response.timed_out = true;
            break;
        }
        if response.files_scanned >= options.max_files {
            response.truncated = true;
            break;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            response.files_skipped += 1;
            continue;
        };
        if metadata.len() > MAX_FILE_BYTES {
            response.files_skipped += 1;
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            response.files_skipped += 1;
            continue;
        };
        if looks_binary(&bytes) {
            response.files_skipped += 1;
            continue;
        }
        response.files_scanned += 1;
        let text = String::from_utf8_lossy(&bytes);
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let mut line_offset = 0usize;
        for (line_index, raw_line) in text.split('\n').enumerate() {
            if started.elapsed() >= timeout {
                response.timed_out = true;
                break;
            }
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            for matched in matcher.find_iter(line) {
                if response.hits.len() >= limit {
                    response.truncated = true;
                    break;
                }
                let (preview, match_start, match_len) =
                    preview_window(line, matched.start(), matched.end() - matched.start());
                response.hits.push(SearchHit {
                    path: relative.clone(),
                    line: line_index + 1,
                    column: line[..matched.start()].chars().count() + 1,
                    preview,
                    match_start,
                    match_len,
                    start: line_offset + matched.start(),
                    end: line_offset + matched.end(),
                });
            }
            line_offset += raw_line.len() + 1;
            if response.truncated {
                break;
            }
        }
        if response.truncated || response.timed_out {
            break;
        }
    }
    response.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(response)
}

fn build_walker(root: &Path, options: &SearchOptions) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(!options.hidden)
        .ignore(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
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
            if matches!(name.as_ref(), ".git" | ".hg" | ".svn") {
                return false;
            }
            if IGNORE_DIRS.iter().any(|ignored| ignored == &name) {
                return false;
            }
        }
        true
    });
    if !options.exclude.is_empty() {
        let mut overrides = ignore::overrides::OverrideBuilder::new(root);
        for pattern in &options.exclude {
            let _ = overrides.add(&format!("!{pattern}"));
        }
        if let Ok(overrides) = overrides.build() {
            builder.overrides(overrides);
        }
    }
    builder
}

#[derive(Clone, Debug, Default)]
pub struct ReplaceOutcome {
    pub changed_paths: Vec<String>,
    pub replacements: usize,
    pub files_skipped: usize,
    pub truncated: bool,
    pub timed_out: bool,
    pub errors: Vec<String>,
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
    let query = query.trim();
    if query.is_empty() {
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
        if looks_binary(&bytes) {
            outcome.files_skipped += 1;
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        if !matcher.is_match(&text) {
            continue;
        }
        let replaced = if options.regex {
            matcher.replace_all(&text, replacement).into_owned()
        } else {
            matcher
                .replace_all(&text, regex::NoExpand(replacement))
                .into_owned()
        };
        let count = matcher.find_iter(&text).count();
        if let Err(error) = fs::write(path, replaced.as_bytes()) {
            outcome.errors.push(format!("{}: {error}", path.display()));
            continue;
        }
        outcome.replacements += count;
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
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
    let replacement = if options.regex {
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
    let mut output = text.to_string();
    output.replace_range(start..end, &replacement);
    Ok(output)
}

fn build_matcher(query: &str, options: &SearchOptions) -> Result<Regex, SearchError> {
    let pattern = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let pattern = if options.whole_word {
        format!(r"\b(?:{pattern})\b")
    } else {
        pattern
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .size_limit(2 * 1024 * 1024)
        .build()
        .map_err(|error| SearchError::BadRegex(error.to_string()))
}

fn preview_window(line: &str, start: usize, len: usize) -> (String, usize, usize) {
    let chars: Vec<char> = line.chars().collect();
    let start_char = line[..start].chars().count();
    let end_char = start_char + line[start..start + len].chars().count();
    let context = PREVIEW_CHARS.saturating_sub(end_char - start_char) / 2;
    let from = start_char.saturating_sub(context);
    let to = (end_char + context).min(chars.len());
    let preview: String = chars[from..to].iter().collect();
    (preview, start_char - from, end_char - start_char)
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
