//! Workspace-scoped filesystem operations.
//!
//! Every public path is relative to the workspace root. The root is canonicalized
//! once; reads canonicalize the target and writes canonicalize the parent so a
//! symlink cannot escape the workspace. The final component is never followed
//! for mutations.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

pub const LIST_LIMIT: usize = 2000;
pub const READ_LIMIT: u64 = 50 * 1024 * 1024;
pub const TEXT_LIMIT: usize = 5 * 1024 * 1024;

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

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub abs_path: PathBuf,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub mtime: Option<u64>,
    pub has_children: bool,
}

#[derive(Clone, Debug)]
pub struct Listing {
    pub path: String,
    pub abs_path: PathBuf,
    pub entries: Vec<Entry>,
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub struct FileContent {
    pub path: String,
    pub abs_path: PathBuf,
    pub text: String,
    pub etag: String,
    pub mtime: u64,
    pub size: u64,
    pub language: String,
    pub binary: bool,
    pub image: bool,
    pub truncated: bool,
    pub line_count: usize,
}

#[derive(Clone, Debug)]
pub struct WriteResult {
    pub etag: String,
    pub mtime: u64,
    pub size: u64,
    pub line_count: usize,
}

#[derive(Clone, Debug)]
pub struct FindHit {
    pub path: String,
    pub name: String,
    pub kind: EntryKind,
    pub score: i32,
}

#[derive(Clone, Debug)]
pub enum FsError {
    BadPath(String),
    NotFound(String),
    Exists(String),
    NotEmpty(String),
    IsDirectory(String),
    TooLarge(String),
    Conflict {
        current_etag: String,
        mtime: u64,
        size: u64,
    },
    Io(String),
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadPath(path) => write!(f, "invalid path: {path}"),
            Self::NotFound(path) => write!(f, "not found: {path}"),
            Self::Exists(path) => write!(f, "already exists: {path}"),
            Self::NotEmpty(path) => write!(f, "directory is not empty: {path}"),
            Self::IsDirectory(path) => write!(f, "is a directory: {path}"),
            Self::TooLarge(path) => write!(f, "file is too large: {path}"),
            Self::Conflict { current_etag, .. } => {
                write!(f, "file changed on disk (etag {current_etag})")
            }
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FsError {}

impl From<std::io::Error> for FsError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::NotFound(error.to_string()),
            std::io::ErrorKind::AlreadyExists => Self::Exists(error.to_string()),
            std::io::ErrorKind::PermissionDenied => Self::Io(error.to_string()),
            _ => Self::Io(error.to_string()),
        }
    }
}

pub struct LocalFs {
    root: PathBuf,
}

impl LocalFs {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, FsError> {
        let root = root.into();
        let root =
            fs::canonicalize(&root).map_err(|_| FsError::NotFound(root.display().to_string()))?;
        if !root.is_dir() {
            return Err(FsError::BadPath(root.display().to_string()));
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self, relative: &str, show_hidden: bool) -> Result<Listing, FsError> {
        let (path, abs) = self.resolve_read(relative)?;
        if !abs.is_dir() {
            return Err(FsError::BadPath(path));
        }
        let mut entries = Vec::new();
        let mut truncated = false;
        let read = fs::read_dir(&abs)?;
        for item in read.flatten() {
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            let name = item.file_name().to_string_lossy().to_string();
            if name == ".git" || name == ".hg" || name == ".svn" {
                continue;
            }
            let is_dir = file_type.is_dir();
            if is_dir && IGNORE_DIRS.iter().any(|ignored| ignored == &name) {
                continue;
            }
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if !validate_name(&name).is_ok() {
                continue;
            }
            if entries.len() >= LIST_LIMIT {
                truncated = true;
                break;
            }
            let metadata = item.metadata().ok();
            let kind = if file_type.is_symlink() {
                EntryKind::Symlink
            } else if is_dir {
                EntryKind::Dir
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            entries.push(Entry {
                name: name.clone(),
                path: join_rel(&path, &name),
                abs_path: item.path(),
                kind,
                size: metadata
                    .as_ref()
                    .filter(|_| kind == EntryKind::File)
                    .map(|m| m.len()),
                mtime: metadata
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(to_secs),
                has_children: is_dir && directory_has_children(&item.path()),
            });
        }
        entries.sort_by(|left, right| {
            let left_dir = left.kind == EntryKind::Dir;
            let right_dir = right.kind == EntryKind::Dir;
            right_dir
                .cmp(&left_dir)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(Listing {
            path,
            abs_path: abs,
            entries,
            truncated,
        })
    }

    pub fn read_file(&self, relative: &str) -> Result<FileContent, FsError> {
        let (path, abs) = self.resolve_read(relative)?;
        let metadata = fs::metadata(&abs)?;
        if metadata.is_dir() {
            return Err(FsError::IsDirectory(path));
        }
        if metadata.len() > READ_LIMIT {
            return Err(FsError::TooLarge(path));
        }
        let mut bytes = Vec::new();
        File::open(&abs)?.read_to_end(&mut bytes)?;
        let etag = make_etag(&metadata, &bytes);
        let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
        let size = metadata.len();
        let extension = abs
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let image = is_image_extension(&extension);
        let binary = image || looks_binary(&bytes);
        if binary {
            return Ok(FileContent {
                path,
                abs_path: abs,
                text: String::new(),
                etag,
                mtime,
                size,
                language: if image {
                    "image".to_string()
                } else {
                    "binary".to_string()
                },
                binary: true,
                image,
                truncated: false,
                line_count: 0,
            });
        }

        let truncated = bytes.len() > TEXT_LIMIT;
        let slice = &bytes[..bytes.len().min(TEXT_LIMIT)];
        let text = String::from_utf8_lossy(slice).replace("\r\n", "\n");
        let line_count = text.lines().count().max(1);
        Ok(FileContent {
            path,
            abs_path: abs,
            text,
            etag,
            mtime,
            size,
            language: language_for(&extension).to_string(),
            binary: false,
            image: false,
            truncated,
            line_count,
        })
    }

    pub fn write_file(
        &self,
        relative: &str,
        text: &str,
        expected_etag: Option<&str>,
        force: bool,
    ) -> Result<WriteResult, FsError> {
        let (path, target) = self.resolve_parent(relative)?;
        let existing = fs::symlink_metadata(&target).ok();
        if let Some(metadata) = existing.as_ref() {
            if metadata.is_dir() {
                return Err(FsError::IsDirectory(path));
            }
            if !force {
                let bytes = fs::read(&target)?;
                let current = make_etag(metadata, &bytes);
                if expected_etag != Some(current.as_str()) {
                    return Err(FsError::Conflict {
                        current_etag: current,
                        mtime: metadata.modified().ok().and_then(to_secs).unwrap_or(0),
                        size: metadata.len(),
                    });
                }
            }
        } else if expected_etag.is_some() && !force {
            return Err(FsError::NotFound(path));
        }

        let parent = target
            .parent()
            .ok_or_else(|| FsError::BadPath(path.clone()))?;
        let temp = parent.join(format!(
            ".{}-tmp-{}-{}",
            cob_brand::SLUG,
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| -> Result<(), FsError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(text.as_bytes())?;
            file.flush()?;
            if let Some(metadata) = existing.as_ref() {
                let _ = fs::set_permissions(&temp, metadata.permissions());
            }
            if target.exists() {
                fs::remove_file(&target)?;
            }
            fs::rename(&temp, &target)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
            if let Err(error) = result {
                return Err(error);
            }
        }

        let metadata = fs::metadata(&target)?;
        let bytes = text.as_bytes();
        Ok(WriteResult {
            etag: make_etag(&metadata, bytes),
            mtime: metadata.modified().ok().and_then(to_secs).unwrap_or(0),
            size: metadata.len(),
            line_count: text.lines().count().max(1),
        })
    }

    pub fn create_file(&self, relative: &str) -> Result<Entry, FsError> {
        let (path, target) = self.resolve_parent(relative)?;
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| FsError::BadPath(path.clone()))?
            .to_string();
        validate_name(&name)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    FsError::Exists(path.clone())
                } else {
                    FsError::Io(error.to_string())
                }
            })?;
        file.write_all(b"")?;
        let metadata = fs::metadata(&target)?;
        Ok(Entry {
            name,
            path,
            abs_path: target.clone(),
            kind: EntryKind::File,
            size: Some(metadata.len()),
            mtime: metadata.modified().ok().and_then(to_secs),
            has_children: false,
        })
    }

    pub fn create_dir(&self, relative: &str) -> Result<Entry, FsError> {
        let (path, target) = self.resolve_parent(relative)?;
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| FsError::BadPath(path.clone()))?
            .to_string();
        validate_name(&name)?;
        fs::create_dir(&target).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                FsError::Exists(path.clone())
            } else {
                FsError::Io(error.to_string())
            }
        })?;
        Ok(Entry {
            name,
            path,
            abs_path: target.clone(),
            kind: EntryKind::Dir,
            size: None,
            mtime: fs::metadata(&target)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(to_secs),
            has_children: false,
        })
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), FsError> {
        let (from_path, source) = self.resolve_read(from)?;
        let (to_path, target) = self.resolve_parent(to)?;
        if from_path == to_path {
            return Ok(());
        }
        if source.is_dir() && target.starts_with(&source) {
            return Err(FsError::BadPath(to_path));
        }
        if target.exists() {
            let same = cfg!(windows)
                && source
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&target.to_string_lossy());
            if !same {
                return Err(FsError::Exists(to_path));
            }
            return fs::rename(&source, &target).map_err(FsError::from);
        }
        fs::rename(&source, &target)?;
        Ok(())
    }

    /// Copy a file or directory tree to a new workspace-relative path. The
    /// destination must not exist; callers handle conflict naming.
    pub fn copy(&self, from: &str, to: &str) -> Result<(), FsError> {
        let (from_path, source) = self.resolve_read(from)?;
        let (to_path, target) = self.resolve_parent(to)?;
        if from_path == to_path {
            return Ok(());
        }
        if source.is_dir() && target.starts_with(&source) {
            return Err(FsError::BadPath(to_path));
        }
        if target.exists() {
            return Err(FsError::Exists(to_path));
        }
        copy_tree(&source, &target).map_err(FsError::from)?;
        Ok(())
    }

    /// Move a workspace entry to the platform trash. The final component is
    /// not followed, so a symlink is moved rather than its target.
    pub fn delete_to_trash(&self, relative: &str) -> Result<(), FsError> {
        let (_path, target) = self.resolve_parent(relative)?;
        trash::delete(&target).map_err(|error| FsError::Io(error.to_string()))?;
        Ok(())
    }

    pub fn delete(&self, relative: &str, recursive: bool) -> Result<(), FsError> {
        let (path, target) = self.resolve_read(relative)?;
        if path.is_empty() {
            return Err(FsError::BadPath(path));
        }
        let metadata = fs::symlink_metadata(&target)?;
        if metadata.file_type().is_symlink() || metadata.is_file() {
            return fs::remove_file(&target).map_err(FsError::from);
        }
        if !metadata.is_dir() {
            return Err(FsError::BadPath(path));
        }
        if recursive {
            return fs::remove_dir_all(&target).map_err(FsError::from);
        }
        if directory_has_children(&target) {
            return Err(FsError::NotEmpty(path));
        }
        fs::remove_dir(&target).map_err(FsError::from)
    }

    pub fn find(&self, query: &str, limit: usize) -> Result<Vec<FindHit>, FsError> {
        self.find_with(query, limit, None)
    }

    /// Like [`find`](Self::find), but stops walking after `timeout`. Large
    /// workspace roots can be entire drives, so callers that search on every
    /// keystroke need a bounded scan.
    pub fn find_with_timeout(
        &self,
        query: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Vec<FindHit>, FsError> {
        self.find_with(query, limit, Some(timeout))
    }

    fn find_with(
        &self,
        query: &str,
        limit: usize,
        timeout: Option<Duration>,
    ) -> Result<Vec<FindHit>, FsError> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 200);
        let started = Instant::now();
        let mut hits = Vec::new();
        let mut stack = vec![(self.root.clone(), String::new())];
        'walk: while let Some((dir, rel)) = stack.pop() {
            if timeout.is_some_and(|timeout| started.elapsed() >= timeout) {
                break;
            }
            let Ok(read) = fs::read_dir(&dir) else {
                continue;
            };
            for item in read.flatten() {
                if timeout.is_some_and(|timeout| started.elapsed() >= timeout) {
                    break 'walk;
                }
                let Ok(file_type) = item.file_type() else {
                    continue;
                };
                let name = item.file_name().to_string_lossy().to_string();
                if name == ".git" || name == ".hg" || name == ".svn" {
                    continue;
                }
                let child_rel = join_rel(&rel, &name);
                if file_type.is_dir() {
                    if IGNORE_DIRS.iter().any(|ignored| ignored == &name) || name.starts_with('.') {
                        continue;
                    }
                    stack.push((item.path(), child_rel));
                    continue;
                }
                if !file_type.is_file() || name.starts_with('.') {
                    continue;
                }
                let Some(score) = fuzzy_file_score(&query, &name, &child_rel) else {
                    continue;
                };
                hits.push(FindHit {
                    path: child_rel,
                    name,
                    kind: EntryKind::File,
                    score,
                });
            }
        }
        hits.sort_by_key(|hit| hit.score);
        hits.truncate(limit);
        Ok(hits)
    }

    fn resolve_read(&self, relative: &str) -> Result<(String, PathBuf), FsError> {
        let normalized = normalize_rel(relative)?;
        let candidate = if normalized.is_empty() {
            self.root.clone()
        } else {
            self.root.join(&normalized)
        };
        let canonical = fs::canonicalize(&candidate).map_err(|_| {
            FsError::NotFound(if normalized.is_empty() {
                ".".to_string()
            } else {
                normalized.clone()
            })
        })?;
        if !is_inside(&self.root, &canonical) {
            return Err(FsError::BadPath(normalized));
        }
        Ok((normalized, canonical))
    }

    fn resolve_parent(&self, relative: &str) -> Result<(String, PathBuf), FsError> {
        let normalized = normalize_rel(relative)?;
        if normalized.is_empty() {
            return Err(FsError::BadPath(".".to_string()));
        }
        let path = Path::new(&normalized);
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| FsError::BadPath(normalized.clone()))?
            .to_string();
        validate_name(&name)?;
        let parent_rel = path.parent().unwrap_or_else(|| Path::new(""));
        let parent = if parent_rel.as_os_str().is_empty() {
            self.root.clone()
        } else {
            fs::canonicalize(self.root.join(parent_rel))
                .map_err(|_| FsError::NotFound(parent_rel.display().to_string()))?
        };
        if !is_inside(&self.root, &parent) {
            return Err(FsError::BadPath(normalized));
        }
        Ok((normalized, parent.join(&name)))
    }
}

pub fn normalize_rel(path: &str) -> Result<String, FsError> {
    if path.contains('\0') {
        return Err(FsError::BadPath(path.to_string()));
    }
    let text = path.replace('\\', "/");
    if text.starts_with('/') || text.starts_with("//") {
        return Err(FsError::BadPath(path.to_string()));
    }
    if text.len() >= 2 && text.as_bytes()[1] == b':' {
        return Err(FsError::BadPath(path.to_string()));
    }
    let mut parts = Vec::new();
    for part in text.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(FsError::BadPath(path.to_string()));
        }
        validate_name(part)?;
        parts.push(part);
    }
    Ok(parts.join("/"))
}

pub fn validate_name(name: &str) -> Result<(), FsError> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(FsError::BadPath(name.to_string()));
    }
    if name.chars().count() > 255
        || name
            .chars()
            .any(|ch| ch.is_control() || "<>:\"|?*/\\".contains(ch))
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        return Err(FsError::BadPath(name.to_string()));
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return Err(FsError::BadPath(name.to_string()));
    }
    Ok(())
}

pub fn join_rel(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else {
        format!("{base}/{name}")
    }
}

fn is_inside(root: &Path, candidate: &Path) -> bool {
    candidate == root || candidate.strip_prefix(root).is_ok()
}

/// Score a filename against a case-insensitive fuzzy query. Exact names win
/// over prefixes, then substrings, then subsequences such as `mnrs` for
/// `main.rs`. Lower scores sort first; `None` means no match.
pub fn fuzzy_file_score(query: &str, name: &str, path: &str) -> Option<i32> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }
    let name = name.to_lowercase();
    let path = path.to_lowercase();
    let rank = if name == query {
        0
    } else if name.starts_with(&query) {
        1
    } else if name.contains(&query) {
        2
    } else if let Some(penalty) = subsequence_penalty(&name, &query) {
        3 + penalty.min(40) as i32
    } else if path.contains(&query) {
        100
    } else if let Some(penalty) = subsequence_penalty(&path, &query) {
        200 + penalty.min(80) as i32
    } else {
        return None;
    };
    Some(rank * 1000 + (path.len() as i32).min(999))
}

fn subsequence_penalty(haystack: &str, needle: &str) -> Option<usize> {
    let mut chars = haystack.chars().enumerate();
    let mut previous = None;
    let mut penalty = 0;
    for wanted in needle.chars() {
        loop {
            let (index, candidate) = chars.next()?;
            if candidate != wanted {
                continue;
            }
            if let Some(previous) = previous {
                penalty += index.saturating_sub(previous + 1);
            }
            previous = Some(index);
            break;
        }
    }
    Some(penalty)
}

fn copy_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        // Do not follow links. A link inside a copied directory can point
        // outside the workspace, and copying its target would import data the
        // user did not select.
        return Ok(());
    }
    if metadata.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(&entry.path(), &target.join(entry.file_name()))?;
        }
        return Ok(());
    }
    fs::copy(source, target)?;
    Ok(())
}

fn directory_has_children(path: &Path) -> bool {
    fs::read_dir(path)
        .map(|mut read| read.next().is_some())
        .unwrap_or(false)
}

fn to_secs(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

fn make_etag(metadata: &fs::Metadata, bytes: &[u8]) -> String {
    let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{mtime}-{}-{}", metadata.len(), &hash[..12])
}

fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if bytes.iter().any(|byte| *byte == 0) {
        return true;
    }
    let control = bytes
        .iter()
        .filter(|byte| **byte < 0x09 || (**byte > 0x0d && **byte < 0x20))
        .count();
    control * 100 / bytes.len() > 10
}

fn is_image_extension(extension: &str) -> bool {
    matches!(
        extension,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif"
    )
}

pub fn language_for(extension: &str) -> &'static str {
    match extension {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "mdx" => "markdown",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" | "sass" => "scss",
        "py" => "python",
        "go" => "go",
        "java" => "java",
        "c" | "h" => "c",
        "cpp" | "cc" | "hpp" => "cpp",
        "sh" | "bash" | "zsh" => "shell",
        "ps1" | "psm1" => "powershell",
        "sql" => "sql",
        "xml" => "xml",
        "svg" => "xml",
        "lock" => "text",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cob-fs-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn rejects_traversal_and_absolute_paths() {
        assert!(normalize_rel("../etc/passwd").is_err());
        assert!(normalize_rel("a/../../b").is_err());
        assert!(normalize_rel("/etc/passwd").is_err());
        assert!(normalize_rel("C:\\Windows").is_err());
        assert_eq!(normalize_rel("a\\b/c").unwrap(), "a/b/c");
    }

    #[test]
    fn validates_portable_names() {
        assert!(validate_name("ok.txt").is_ok());
        assert!(validate_name("bad/name").is_err());
        assert!(validate_name("CON").is_err());
        assert!(validate_name("trailing.").is_err());
        assert!(validate_name("a:b").is_err());
    }

    #[test]
    fn list_orders_dirs_first_and_hides_internal_dirs() {
        let root = temp_dir("list");
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir(root.join("node_modules")).unwrap();
        fs::write(root.join("b.txt"), "b").unwrap();
        fs::write(root.join("a.txt"), "a").unwrap();
        fs::write(root.join(".hidden"), "h").unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let listing = fs.list("", false).unwrap();
        assert_eq!(listing.entries[0].name, "src");
        assert!(
            listing
                .entries
                .iter()
                .all(|entry| entry.name != "node_modules")
        );
        assert!(listing.entries.iter().all(|entry| entry.name != ".hidden"));
        let names: Vec<_> = listing
            .entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["a.txt", "b.txt"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn read_write_and_conflict() {
        let root = temp_dir("write");
        let fs = LocalFs::new(&root).unwrap();
        let created = fs.create_file("note.txt").unwrap();
        assert_eq!(created.kind, EntryKind::File);
        let first = fs.write_file("note.txt", "hello\n", None, true).unwrap();
        let read = fs.read_file("note.txt").unwrap();
        assert_eq!(read.text, "hello\n");
        assert_eq!(read.etag, first.etag);
        let updated = fs
            .write_file("note.txt", "hello world\n", Some(&first.etag), false)
            .unwrap();
        assert_ne!(updated.etag, first.etag);
        match fs.write_file("note.txt", "stale", Some(&first.etag), false) {
            Err(FsError::Conflict { .. }) => {}
            other => panic!("expected conflict, got {other:?}"),
        }
        let forced = fs
            .write_file("note.txt", "forced", Some("wrong"), true)
            .unwrap();
        assert!(forced.size > 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rename_and_delete_rules() {
        let root = temp_dir("rename");
        let fs = LocalFs::new(&root).unwrap();
        fs.create_dir("docs").unwrap();
        fs.create_file("docs/a.txt").unwrap();
        assert!(matches!(
            fs.delete("docs", false),
            Err(FsError::NotEmpty(_))
        ));
        fs.rename("docs/a.txt", "docs/b.txt").unwrap();
        assert!(fs.read_file("docs/b.txt").is_ok());
        assert!(fs.rename("docs", "docs/sub").is_err());
        fs.delete("docs", true).unwrap();
        assert!(fs.list("", false).unwrap().entries.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn binary_and_image_detection() {
        let root = temp_dir("binary");
        fs::write(root.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        fs::write(root.join("pic.png"), [0x89, b'P', b'N', b'G']).unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let binary = fs.read_file("bin.dat").unwrap();
        assert!(binary.binary);
        assert!(!binary.image);
        let image = fs.read_file("pic.png").unwrap();
        assert!(image.image);
        assert_eq!(image.language, "image");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn find_scores_exact_then_prefix() {
        let root = temp_dir("find");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let hits = fs.find("main", 10).unwrap();
        assert_eq!(hits[0].name, "main.rs");
        let hits = fs.find("rs", 10).unwrap();
        assert!(!hits.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn copy_file_and_directory_tree() {
        let root = temp_dir("copy");
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::write(root.join("src/a.txt"), "a").unwrap();
        fs::write(root.join("src/nested/b.txt"), "b").unwrap();
        let fs = LocalFs::new(&root).unwrap();

        fs.copy("src", "src copy").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("src copy/a.txt")).unwrap(),
            "a"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src copy/nested/b.txt")).unwrap(),
            "b"
        );

        assert!(matches!(
            fs.copy("src", "src copy"),
            Err(FsError::Exists(_))
        ));
        assert!(fs.copy("src", "src/inside").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn find_supports_fuzzy_subsequences() {
        let root = temp_dir("find-fuzzy");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("README.md"), "").unwrap();
        let fs = LocalFs::new(&root).unwrap();

        // "mnrs" is not a substring of "main.rs", but its characters appear in
        // order. The extension is part of the fuzzy match, like VS Code's quick
        // open.
        let hits = fs.find("mnrs", 10).unwrap();
        assert_eq!(hits[0].name, "main.rs");

        // A full filename still ranks above a path-only match.
        let hits = fs.find("README.md", 10).unwrap();
        assert_eq!(hits[0].path, "README.md");
        let _ = std::fs::remove_dir_all(root);
    }
}
