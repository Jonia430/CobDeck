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
    pub hidden: bool,
    pub limit: usize,
    pub timeout_ms: u64,
    pub max_files: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            regex: false,
            hidden: false,
            limit: 100,
            timeout_ms: 2000,
            max_files: 5000,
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
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRegex(error) => write!(f, "invalid regex: {error}"),
            Self::BadRoot(error) => write!(f, "{error}"),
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
    let mut stack = vec![root.clone()];

    while let Some(dir) = stack.pop() {
        if started.elapsed() >= timeout {
            response.timed_out = true;
            break;
        }
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read.flatten() {
            if response.files_scanned >= options.max_files {
                response.truncated = true;
                break;
            }
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            let name = item.file_name().to_string_lossy().to_string();
            if name == ".git" || name == ".hg" || name == ".svn" {
                continue;
            }
            if !options.hidden && name.starts_with('.') {
                continue;
            }
            if file_type.is_dir() {
                if IGNORE_DIRS.iter().any(|ignored| ignored == &name) {
                    continue;
                }
                stack.push(item.path());
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Ok(metadata) = item.metadata() else {
                response.files_skipped += 1;
                continue;
            };
            if metadata.len() > MAX_FILE_BYTES {
                response.files_skipped += 1;
                continue;
            }
            let Ok(bytes) = fs::read(item.path()) else {
                response.files_skipped += 1;
                continue;
            };
            if looks_binary(&bytes) {
                response.files_skipped += 1;
                continue;
            }
            response.files_scanned += 1;
            let text = String::from_utf8_lossy(&bytes);
            let relative = item
                .path()
                .strip_prefix(&root)
                .unwrap_or(&item.path())
                .to_string_lossy()
                .replace('\\', "/");
            for (line_index, line) in text.split('\n').enumerate() {
                if started.elapsed() >= timeout {
                    response.timed_out = true;
                    break;
                }
                let line = line.strip_suffix('\r').unwrap_or(line);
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
                    });
                }
                if response.truncated {
                    break;
                }
            }
            if response.truncated || response.timed_out {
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

fn build_matcher(query: &str, options: &SearchOptions) -> Result<Regex, SearchError> {
    if options.regex {
        RegexBuilder::new(query)
            .case_insensitive(!options.case_sensitive)
            .size_limit(2 * 1024 * 1024)
            .build()
            .map_err(|error| SearchError::BadRegex(error.to_string()))
    } else {
        RegexBuilder::new(&regex::escape(query))
            .case_insensitive(!options.case_sensitive)
            .build()
            .map_err(|error| SearchError::BadRegex(error.to_string()))
    }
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
