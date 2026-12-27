//! Workspace-scoped filesystem operations.
//!
//! Every public path is relative to the workspace root. The root is canonicalized
//! once; reads canonicalize the target and writes canonicalize the parent so a
//! symlink cannot escape the workspace. The final component is never followed
//! for mutations.

pub mod image;
pub mod json_format;
mod transfer;

pub use transfer::{DownloadChunk, FileDownload, FileUpload};

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use cob_fsops::{
    DestinationPolicy, FsOps, MutationKind, MutationProblem, MutationRequest, WriteDecision,
};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

pub const LIST_LIMIT: usize = 2000;
pub const READ_LIMIT: u64 = 50 * 1024 * 1024;
pub const TEXT_LIMIT: usize = 5 * 1024 * 1024;

/// Cooperative cancellation for a background tree walk.
///
/// The UI keeps one handle per superseded query and flips it when the query
/// changes or the panel closes; the walker checks it between entries and
/// returns what it has. `cob-search` reuses the same type so a content walk
/// and a name walk stop together.
#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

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

/// Byte encoding of a text file. `Utf8Bom` keeps a leading BOM on save;
/// UTF-16 variants keep their endianness and BOM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

impl TextEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
        }
    }
}

/// The dominant line ending of a file. Text in memory is always normalized to
/// `\n`; this records what to write back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
    Cr,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
            Self::Cr => "\r",
        }
    }

    /// Pick the most frequent terminator in raw bytes. A file with no line
    /// break is LF.
    pub fn detect(bytes: &[u8]) -> Self {
        let mut crlf = 0usize;
        let mut cr = 0usize;
        let mut lf = 0usize;
        let mut index = 0usize;
        while index < bytes.len() {
            match bytes[index] {
                b'\r' if bytes.get(index + 1) == Some(&b'\n') => {
                    crlf += 1;
                    index += 2;
                    continue;
                }
                b'\r' => cr += 1,
                b'\n' => lf += 1,
                _ => {}
            }
            index += 1;
        }
        if crlf >= lf && crlf >= cr && crlf > 0 {
            Self::Crlf
        } else if cr > lf && cr > 0 {
            Self::Cr
        } else {
            Self::Lf
        }
    }
}

#[derive(Clone, Debug)]
pub struct FileContent {
    pub path: String,
    pub abs_path: PathBuf,
    /// Canonical workspace root for a local read. `None` for remote content
    /// and for buffers assembled without a file system; image probing uses it
    /// to resolve the relative path through the same containment rules.
    pub root: Option<PathBuf>,
    pub text: String,
    pub etag: String,
    pub mtime: u64,
    pub size: u64,
    pub language: String,
    pub binary: bool,
    pub image: bool,
    pub truncated: bool,
    pub line_count: usize,
    pub encoding: TextEncoding,
    pub eol: LineEnding,
}

/// Raw file bytes plus the same revision metadata [`FileContent`] reports.
#[derive(Clone, Debug)]
pub struct FileBytes {
    pub path: String,
    pub bytes: Vec<u8>,
    pub etag: String,
    pub mtime: u64,
    pub size: u64,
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
    PermissionDenied(String),
    NotADirectory(String),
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
    Unsupported(String),
    Io(String),
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PermissionDenied(message) => f.write_str(message),
            Self::NotADirectory(path) => write!(f, "not a directory: {path}"),
            Self::BadPath(path) => write!(f, "invalid path: {path}"),
            Self::NotFound(path) => write!(f, "not found: {path}"),
            Self::Exists(path) => write!(f, "already exists: {path}"),
            Self::NotEmpty(path) => write!(f, "directory is not empty: {path}"),
            Self::IsDirectory(path) => write!(f, "is a directory: {path}"),
            Self::TooLarge(path) => write!(f, "file is too large: {path}"),
            Self::Conflict { current_etag, .. } => {
                write!(f, "file changed on disk (etag {current_etag})")
            }
            Self::Unsupported(operation) => write!(f, "not supported: {operation}"),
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
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => {
                Self::PermissionDenied(error.to_string())
            }
            std::io::ErrorKind::NotADirectory => Self::NotADirectory(error.to_string()),
            std::io::ErrorKind::IsADirectory => Self::IsDirectory(error.to_string()),
            std::io::ErrorKind::DirectoryNotEmpty => Self::NotEmpty(error.to_string()),
            _ => Self::Io(error.to_string()),
        }
    }
}

/// Only an absent entry permits a create. In particular, never treat an
/// inaccessible destination as an absent file during an optimistic save.
fn existing_entry(path: &Path) -> Result<Option<fs::Metadata>, FsError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn canonical_entry(path: &Path, display: &str) -> Result<PathBuf, FsError> {
    fs::canonicalize(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => FsError::NotFound(display.into()),
        std::io::ErrorKind::NotADirectory => FsError::NotADirectory(display.into()),
        _ => error.into(),
    })
}

/// What a delete actually did. The system trash is not reachable from every
/// host process (a low-integrity process cannot write `$Recycle.Bin`, for
/// example), so a delete may have to be permanent. Callers must not offer an
/// undo unless this is [`DeleteOutcome::Recycled`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The entry is in the system trash and can be restored.
    Recycled,
    /// The host cannot use the system trash, so the entry is gone for good.
    Permanent,
}

/// How a recycle attempt may interact with the user when the system trash
/// cannot take the entry.
///
/// A writability probe can be wrong (a sandboxed launch, security software
/// blocking writes to `$Recycle.Bin`, or a volume whose bin folder has not
/// been created yet), so the shell is still asked to recycle. The prompt only
/// decides what happens when Windows itself knows it has to destroy the entry:
/// `Silent` refuses, `ConfirmPermanent` shows the same question Explorer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrashPrompt {
    /// Never show UI. The delete fails and the entry stays on disk.
    Silent,
    /// Let the shell ask before it permanently deletes.
    ConfirmPermanent,
}

#[derive(Clone)]
pub struct LocalFs {
    root: PathBuf,
    /// Extra gitignore-style exclusions from settings.
    excludes: Vec<String>,
}

impl LocalFs {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, FsError> {
        let root = root.into();
        let root = canonical_entry(&root, &root.to_string_lossy())?;
        if !root.metadata()?.is_dir() {
            return Err(FsError::NotADirectory(root.display().to_string()));
        }
        Ok(Self {
            root,
            excludes: Vec::new(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Replace the settings-driven exclusion globs. Patterns use gitignore
    /// syntax and are relative to the workspace root.
    pub fn set_excludes(&mut self, excludes: Vec<String>) {
        self.excludes = excludes
            .into_iter()
            .map(|pattern| pattern.trim().to_string())
            .filter(|pattern| !pattern.is_empty())
            .collect();
    }

    fn walk_builder(&self, hidden: bool) -> ignore::WalkBuilder {
        let mut builder = ignore::WalkBuilder::new(&self.root);
        builder
            .hidden(hidden)
            .ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .parents(false)
            .require_git(false)
            .ignore_case_insensitive(cfg!(windows))
            .follow_links(false);
        if !self.excludes.is_empty() {
            let mut overrides = ignore::overrides::OverrideBuilder::new(&self.root);
            for pattern in &self.excludes {
                let _ = overrides.add(&format!("!{pattern}"));
            }
            if let Ok(overrides) = overrides.build() {
                builder.overrides(overrides);
            }
        }
        builder
    }

    /// List one directory for the FILES tree.
    ///
    /// The tree mirrors the disk: `.gitignore`, `.git/info/exclude` and the
    /// built-in dependency directories are deliberately **not** applied here,
    /// matching an IDE explorer. Only VCS metadata, invalid names, hidden
    /// entries (unless `show_hidden`) and the entry cap are filtered. File-name
    /// search (`find`) is independent of `.gitignore` as well.
    pub fn list(&self, relative: &str, show_hidden: bool) -> Result<Listing, FsError> {
        let (path, abs) = self.resolve_read(relative)?;
        if !abs.metadata()?.is_dir() {
            return Err(FsError::NotADirectory(path));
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
            // Dependency/build directories (`target`, `node_modules`, ...)
            // are listed like any other directory: the tree mirrors what is on
            // disk. Search walks still prune them for speed, but the FILES
            // watcher and Git refresh must not classify paths by name.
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
        let encoding = detect_encoding(&bytes);
        // A UTF-16 file is full of NUL bytes in its raw form; decide binary by
        // the decoded text instead of the raw bytes.
        let binary = image
            || match encoding {
                TextEncoding::Utf8 | TextEncoding::Utf8Bom => looks_binary(&bytes),
                TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
                    looks_binary(decode_text(&bytes, encoding).as_bytes())
                }
            };
        if binary {
            return Ok(FileContent {
                path,
                abs_path: abs,
                root: Some(self.root.clone()),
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
                encoding,
                eol: LineEnding::Lf,
            });
        }

        let truncated = bytes.len() > TEXT_LIMIT;
        let slice = &bytes[..bytes.len().min(TEXT_LIMIT)];
        let eol = detect_eol(slice, encoding);
        let text = decode_text(slice, encoding);
        let line_count = text.lines().count().max(1);
        Ok(FileContent {
            path,
            abs_path: abs,
            root: Some(self.root.clone()),
            text,
            etag,
            mtime,
            size,
            language: language_for(&extension).to_string(),
            binary: false,
            image: false,
            truncated,
            line_count,
            encoding,
            eol,
        })
    }

    /// Read the original bytes of a file for a byte-exact comparison. This
    /// follows the same containment and size rules as [`Self::read_file`].
    pub fn read_bytes(&self, relative: &str) -> Result<Vec<u8>, FsError> {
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
        Ok(bytes)
    }

    /// Read raw file bytes together with the same etag and metadata that
    /// [`Self::read_file`] reports. Follows the same containment and size
    /// rules as [`Self::read_bytes`].
    pub fn read_bytes_meta(&self, relative: &str) -> Result<FileBytes, FsError> {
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
        Ok(FileBytes {
            path,
            bytes,
            etag,
            mtime,
            size,
        })
    }

    pub fn write_file(
        &self,
        relative: &str,
        text: &str,
        expected_etag: Option<&str>,
        force: bool,
    ) -> Result<WriteResult, FsError> {
        self.write_file_encoded(
            relative,
            text,
            TextEncoding::Utf8,
            LineEnding::Lf,
            expected_etag,
            force,
        )
    }

    /// Write `text` using the file's original encoding and line ending. The
    /// in-memory text always uses `\n`; `eol` is applied here so a CRLF file
    /// does not silently become LF.
    pub fn write_file_encoded(
        &self,
        relative: &str,
        text: &str,
        encoding: TextEncoding,
        eol: LineEnding,
        expected_etag: Option<&str>,
        force: bool,
    ) -> Result<WriteResult, FsError> {
        let bytes = encode_text(text, encoding, eol);
        self.write_bytes_checked(
            relative,
            &bytes,
            expected_etag,
            force,
            text.lines().count().max(1),
        )
    }

    /// Write raw bytes (an upload or a binary copy). The caller decides
    /// whether an existing target may be replaced; this path never decodes.
    pub fn write_bytes(&self, relative: &str, bytes: &[u8]) -> Result<WriteResult, FsError> {
        let line_count = bytes.iter().filter(|byte| **byte == b'\n').count() + 1;
        self.write_bytes_checked(relative, bytes, None, false, line_count)
    }

    fn write_bytes_checked(
        &self,
        relative: &str,
        bytes: &[u8],
        expected_etag: Option<&str>,
        force: bool,
        line_count: usize,
    ) -> Result<WriteResult, FsError> {
        let (path, target) = self.resolve_parent(relative)?;
        let existing = existing_entry(&target)?;
        if let Some(metadata) = existing.as_ref()
            && metadata.is_dir()
        {
            return Err(FsError::IsDirectory(path));
        }
        let current = if force || expected_etag.is_none() {
            None
        } else if let Some(metadata) = existing.as_ref() {
            let current = fs::read(&target)?;
            Some((
                make_etag(metadata, &current),
                metadata.modified().ok().and_then(to_secs).unwrap_or(0),
                metadata.len(),
            ))
        } else {
            None
        };
        match self.evaluate_write(
            expected_etag,
            force,
            current
                .as_ref()
                .map(|(etag, mtime, size)| (etag.as_str(), *mtime, *size)),
        ) {
            WriteDecision::Proceed => {}
            WriteDecision::Missing => return Err(FsError::NotFound(path)),
            WriteDecision::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                return Err(FsError::Conflict {
                    current_etag,
                    mtime,
                    size,
                });
            }
        }

        let parent = target
            .parent()
            .ok_or_else(|| FsError::BadPath(path.clone()))?;
        let temp = parent.join(self.temp_file_name("tmp"));
        let result = (|| -> Result<(), FsError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(bytes)?;
            // Make the bytes durable before the rename: a crash after this
            // point must not leave an empty file where the old one was.
            file.sync_all()?;
            if let Some(metadata) = existing.as_ref() {
                let _ = fs::set_permissions(&temp, metadata.permissions());
            }
            // Rename replaces the target atomically (MoveFileExW with
            // MOVEFILE_REPLACE_EXISTING on Windows). Deleting first would
            // destroy the original whenever the rename then failed.
            fs::rename(&temp, &target)?;
            Ok(())
        })();
        if result.is_err() {
            // The temp file may have inherited a read-only flag from the
            // target; clear it so the cleanup unlink can succeed.
            clear_readonly(&temp);
            let _ = fs::remove_file(&temp);
            if let Err(error) = result {
                return Err(error);
            }
        }

        let metadata = fs::metadata(&target)?;
        Ok(WriteResult {
            etag: make_etag(&metadata, bytes),
            mtime: metadata.modified().ok().and_then(to_secs).unwrap_or(0),
            size: metadata.len(),
            line_count,
        })
    }

    /// Metadata for a single workspace entry.
    pub fn stat(&self, relative: &str) -> Result<Entry, FsError> {
        let (path, abs) = self.resolve_read(relative)?;
        let metadata = fs::symlink_metadata(&abs)?;
        let name = abs
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_string();
        let kind = if metadata.file_type().is_symlink() {
            EntryKind::Symlink
        } else if metadata.is_dir() {
            EntryKind::Dir
        } else if metadata.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        Ok(Entry {
            name,
            path,
            abs_path: abs.clone(),
            kind,
            size: (kind == EntryKind::File).then_some(metadata.len()),
            mtime: metadata.modified().ok().and_then(to_secs),
            has_children: kind == EntryKind::Dir && directory_has_children(&abs),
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
                    FsError::from(error)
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
                FsError::from(error)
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
        // Both sides resolve the parent only: renaming a symlink moves the
        // link, it never moves the file or directory it points at.
        let (from_path, source) = self.resolve_parent(from)?;
        let (to_path, target) = self.resolve_parent(to)?;
        let source_meta = fs::symlink_metadata(&source)?;
        let check = self
            .check_mutation(&MutationRequest {
                kind: MutationKind::Rename,
                from: &from_path,
                to: &to_path,
                source_is_dir: source_meta.is_dir(),
                source_is_symlink: source_meta.file_type().is_symlink(),
                destination_exists: existing_entry(&target)?.is_some(),
                policy: DestinationPolicy::MustNotExist,
            })
            .map_err(|problem| mutation_error(problem, &to_path))?;
        if check.no_op {
            return Ok(());
        }
        fs::rename(&source, &target).map_err(FsError::from)
    }

    /// Copy a file or directory tree to a new workspace-relative path. The
    /// destination must not exist; callers handle conflict naming.
    pub fn copy(&self, from: &str, to: &str) -> Result<(), FsError> {
        let (from_path, source) = self.resolve_parent(from)?;
        let (to_path, target) = self.resolve_parent(to)?;
        let source_meta = fs::symlink_metadata(&source)?;
        let check = self
            .check_mutation(&MutationRequest {
                kind: MutationKind::Copy,
                from: &from_path,
                to: &to_path,
                source_is_dir: source_meta.is_dir(),
                source_is_symlink: source_meta.file_type().is_symlink(),
                destination_exists: existing_entry(&target)?.is_some(),
                policy: DestinationPolicy::MustNotExist,
            })
            .map_err(|problem| match problem {
                // Links inside a copied directory are skipped; a link as the
                // source itself would silently copy nothing, so say so.
                MutationProblem::SymlinkCopySource => {
                    FsError::Unsupported(format!("copying symlink {from_path}"))
                }
                other => mutation_error(other, &to_path),
            })?;
        if check.no_op {
            return Ok(());
        }
        copy_tree(&source, &target).map_err(FsError::from)?;
        Ok(())
    }

    /// Whether a delete in this process can reach the system trash. Sandboxed
    /// hosts (low integrity, for example) cannot write `$Recycle.Bin`, and the
    /// shell silently destroys the entry instead of recycling it, so the UI
    /// asks before deleting rather than promising a restore it cannot deliver.
    pub fn can_recycle(&self) -> bool {
        #[cfg(windows)]
        {
            windows_recycle_available(&self.root)
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    /// Delete a workspace entry, preferring the system trash.
    ///
    /// The final component is not followed, so a symlink is moved rather than
    /// its target. Never shows UI: when the shell cannot recycle the entry the
    /// delete fails and the entry is left alone (see [`TrashPrompt::Silent`]).
    pub fn delete_to_trash(&self, relative: &str) -> Result<DeleteOutcome, FsError> {
        self.delete_to_trash_with(relative, TrashPrompt::Silent)
    }

    /// Delete a workspace entry into the system trash, asking the user through
    /// the Windows confirmation only when the entry would otherwise be
    /// destroyed. The entry is never permanently deleted behind the caller's
    /// back: without `ConfirmPermanent` an unusable trash is an error.
    pub fn delete_to_trash_with(
        &self,
        relative: &str,
        prompt: TrashPrompt,
    ) -> Result<DeleteOutcome, FsError> {
        let (path, target) = self.resolve_parent(relative)?;
        if existing_entry(&target)?.is_none() {
            return Err(FsError::NotFound(path));
        }
        #[cfg(windows)]
        {
            let before = newest_recycle_entry(&target).map(|entry| entry.0);
            let recyclable = self.can_recycle();
            if !recyclable && prompt == TrashPrompt::Silent {
                return Err(FsError::Unsupported(format!(
                    "the system trash is not writable for {}",
                    target.display()
                )));
            }
            // The shell recycles when it can; `ConfirmPermanent` only changes
            // what happens when Windows has to destroy the entry instead.
            windows_trash(&target, recyclable)?;
            // The shell can still fall back to a permanent delete (size
            // limits, a race on the bin folder). Trust the recycle-bin
            // metadata, not the return code, before promising an undo.
            let recycled = newest_recycle_entry(&target).map(|entry| entry.0) != before;
            Ok(if recycled {
                DeleteOutcome::Recycled
            } else {
                DeleteOutcome::Permanent
            })
        }
        #[cfg(not(windows))]
        {
            let _ = prompt;
            trash::delete(&target).map_err(|error| {
                // The freedesktop backend reports the failing path. Preserve
                // source-side failures, but never retry with a hard delete
                // when it cannot create or write to the trash directory.
                #[cfg(all(
                    unix,
                    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
                ))]
                if let trash::Error::FileSystem {
                    path: failed,
                    source,
                } = error
                {
                    if failed != target
                        && matches!(
                            source.kind(),
                            std::io::ErrorKind::PermissionDenied
                                | std::io::ErrorKind::ReadOnlyFilesystem
                                | std::io::ErrorKind::NotADirectory
                                | std::io::ErrorKind::Unsupported
                        )
                    {
                        return FsError::Unsupported("system trash unavailable".into());
                    }
                    return FsError::from(source);
                }
                FsError::Io(error.to_string())
            })?;
            Ok(DeleteOutcome::Recycled)
        }
    }

    /// Restore the most recently deleted copy of `relative` from the system
    /// trash. Windows reads the recycle-bin `$I` metadata directly so restore
    /// does not depend on a shell UI session; freedesktop uses the `trash`
    /// crate's `os_limited` API. macOS has no restore API and reports
    /// `Unsupported`.
    #[cfg(windows)]
    pub fn restore_from_trash(&self, relative: &str) -> Result<(), FsError> {
        let (_path, target) = self.resolve_parent(relative)?;
        restore_windows_trash(&target, relative)
    }

    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    pub fn restore_from_trash(&self, relative: &str) -> Result<(), FsError> {
        let (path, target) = self.resolve_parent(relative)?;
        if existing_entry(&target)?.is_some() {
            return Err(FsError::Exists(path));
        }
        let items = trash::os_limited::list().map_err(|error| match error {
            trash::Error::FileSystem { source, .. } => FsError::from(source),
            _ => FsError::Io(error.to_string()),
        })?;
        let item = items
            .into_iter()
            .filter(|item| item.original_path() == target)
            .max_by_key(|item| item.time_deleted)
            .ok_or_else(|| FsError::NotFound(path.clone()))?;
        trash::os_limited::restore_all([item]).map_err(|error| match error {
            trash::Error::RestoreCollision { .. } => FsError::Exists(path),
            trash::Error::FileSystem { source, .. } => FsError::from(source),
            other => FsError::Io(other.to_string()),
        })?;
        Ok(())
    }

    #[cfg(not(any(
        windows,
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    )))]
    pub fn restore_from_trash(&self, _relative: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported(
            "restoring from the system trash".to_string(),
        ))
    }

    pub fn delete(&self, relative: &str, recursive: bool) -> Result<(), FsError> {
        // Deleting resolves the parent only, so a symlink is removed as a link
        // and never as the file or directory it points at.
        let (path, target) = self.resolve_parent(relative)?;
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
        self.find_with(query, limit, None, None)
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
        self.find_with(query, limit, Some(timeout), None)
    }

    /// [`Self::find_with_timeout`] with cooperative cancellation.
    ///
    /// A superseded query can stop the walk between two entries instead of
    /// running to its timeout while the next query already started.
    pub fn find_with_timeout_cancelled(
        &self,
        query: &str,
        limit: usize,
        timeout: Duration,
        cancel: &Cancellation,
    ) -> Result<Vec<FindHit>, FsError> {
        self.find_with(query, limit, Some(timeout), Some(cancel))
    }

    fn find_with(
        &self,
        query: &str,
        limit: usize,
        timeout: Option<Duration>,
        cancel: Option<&Cancellation>,
    ) -> Result<Vec<FindHit>, FsError> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || cancel.is_some_and(Cancellation::is_cancelled) {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 200);
        let started = Instant::now();
        let mut hits = Vec::new();
        let mut builder = self.walk_builder(true);
        builder.filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !(entry.file_type().is_some_and(|kind| kind.is_dir())
                && IGNORE_DIRS.iter().any(|ignored| ignored == &name))
        });
        for entry in builder.build().flatten() {
            if timeout.is_some_and(|timeout| started.elapsed() >= timeout)
                || cancel.is_some_and(Cancellation::is_cancelled)
            {
                break;
            }
            let Some(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_file() {
                continue;
            }
            let path = entry.path();
            let Ok(relative) = path.strip_prefix(&self.root) else {
                continue;
            };
            let child_rel = relative.to_string_lossy().replace('\\', "/");
            let name = entry.file_name().to_string_lossy().to_string();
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
        let canonical = canonical_entry(
            &candidate,
            if normalized.is_empty() {
                "."
            } else {
                &normalized
            },
        )?;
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
            canonical_entry(&self.root.join(parent_rel), &parent_rel.to_string_lossy())?
        };
        if !is_inside(&self.root, &parent) {
            return Err(FsError::BadPath(normalized));
        }
        if !parent.metadata()?.is_dir() {
            return Err(FsError::NotADirectory(
                parent_rel.to_string_lossy().into_owned(),
            ));
        }
        Ok((normalized, parent.join(&name)))
    }
}

impl FsOps for LocalFs {
    fn case_insensitive_paths(&self) -> bool {
        // NTFS compares path names case-insensitively; a case-only rename
        // targets the same file rather than an existing destination.
        cfg!(windows)
    }
}

fn mutation_error(problem: MutationProblem, to_path: &str) -> FsError {
    match problem {
        MutationProblem::DestinationExists => FsError::Exists(to_path.to_string()),
        MutationProblem::DestinationInsideSource => FsError::BadPath(to_path.to_string()),
        // Only a copy can produce this; `copy` maps it with the source path.
        MutationProblem::SymlinkCopySource => FsError::Unsupported("copying a symlink".to_string()),
    }
}

pub fn normalize_rel(path: &str) -> Result<String, FsError> {
    if path.contains('\0') {
        return Err(FsError::BadPath(path.to_string()));
    }
    // Windows accepts both separators; on Unix a backslash is an ordinary
    // file-name character and rewriting it would address a different file.
    let text = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    };
    if text.starts_with('/') || text.starts_with("//") {
        return Err(FsError::BadPath(path.to_string()));
    }
    // `C:` is a drive prefix only on Windows; on Unix it is a legal name.
    if cfg!(windows) && text.len() >= 2 && text.as_bytes()[1] == b':' {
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
    // `/` separates path components on every platform, and control characters
    // (including NUL) cannot round-trip through the UI or a patch header.
    if name.chars().count() > 255 || name.chars().any(|ch| ch.is_control() || ch == '/') {
        return Err(FsError::BadPath(name.to_string()));
    }
    // The rest of the rules are Win32 restrictions. A POSIX file named
    // `a:b` or `notes.` is legal and must stay visible in the tree.
    #[cfg(windows)]
    {
        if name.chars().any(|ch| "<>:\"|?*\\".contains(ch))
            || name.ends_with('.')
            || name.ends_with(' ')
        {
            return Err(FsError::BadPath(name.to_string()));
        }
        let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
        const RESERVED: &[&str] = &[
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ];
        if RESERVED.contains(&stem.as_str()) {
            return Err(FsError::BadPath(name.to_string()));
        }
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

/// Normalize a Windows path for comparison against `$I` metadata: strip the
/// verbatim prefix that `canonicalize` adds, unify separators, and fold case.
#[cfg(windows)]
fn normalize_recycle_path(path: &str) -> String {
    let path = path.replace('/', "\\");
    let path = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path
    };
    path.to_lowercase()
}

/// Parse the fixed 28-byte header plus UTF-16 path of a `$I` recycle-bin
/// metadata file. Only Vista+ (version 2) records are supported.
#[cfg(windows)]
fn parse_recycle_metadata(bytes: &[u8]) -> Option<(String, u64)> {
    if bytes.len() < 28 {
        return None;
    }
    let version = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
    if version < 2 {
        return None;
    }
    let deleted = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    let characters = u32::from_le_bytes(bytes[24..28].try_into().ok()?) as usize;
    let end = 28usize.checked_add(characters.checked_mul(2)?)?;
    if end > bytes.len() {
        return None;
    }
    let mut units = Vec::with_capacity(characters);
    for chunk in bytes[28..end].chunks_exact(2) {
        units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    while units.last() == Some(&0) {
        units.pop();
    }
    Some((String::from_utf16_lossy(&units), deleted))
}

/// Encode `target` for `SHFileOperationW`, removing the verbatim prefix that
/// `fs::canonicalize` adds and appending the double NUL terminator the shell
/// API requires.
#[cfg(windows)]
fn shell_wide_path(target: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = target.as_os_str().encode_wide().collect();
    let mut from = Vec::with_capacity(wide.len() + 2);
    let mut start = 0;
    if wide.starts_with(&['\\' as u16, '\\' as u16, '?' as u16, '\\' as u16]) {
        if wide.get(4..8) == Some(&['U' as u16, 'N' as u16, 'C' as u16, '\\' as u16]) {
            // `\\?\UNC\server\share` -> `\\server\share`
            from.extend(['\\' as u16, '\\' as u16]);
            start = 8;
        } else {
            // `\\?\D:\...` -> `D:\...`
            start = 4;
        }
    }
    from.extend_from_slice(&wide[start..]);
    from.extend([0, 0]);
    from
}

/// Send `target` to the Windows Recycle Bin.
///
/// When `recyclable` is true the shell is silent: CobDeck's own dialog already
/// explained what happens. When the writability probe failed, the shell is
/// still asked to recycle (the probe can be wrong), and only if Windows knows
/// it has to destroy the entry does it ask the user first. `FOF_NOERRORUI`
/// keeps a failure from opening a shell error box; the error comes back here.
///
/// `fs::canonicalize` returns a verbatim `\\?\` path, which the shell API
/// rejects, so the prefix is removed before the call.
#[cfg(windows)]
fn windows_trash(target: &Path, recyclable: bool) -> Result<(), FsError> {
    use std::ptr::{null, null_mut};

    #[repr(C)]
    struct ShFileOpStructW {
        hwnd: *mut core::ffi::c_void,
        w_func: u32,
        p_from: *const u16,
        p_to: *const u16,
        f_flags: u16,
        any_operations_aborted: i32,
        name_mappings: *mut core::ffi::c_void,
        progress_title: *const u16,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHFileOperationW(operation: *mut ShFileOpStructW) -> i32;
    }

    const FO_DELETE: u32 = 3;
    const FOF_SILENT: u16 = 0x0004;
    const FOF_NOCONFIRMATION: u16 = 0x0010;
    const FOF_ALLOWUNDO: u16 = 0x0040;
    const FOF_NOERRORUI: u16 = 0x0400;
    const FOF_WANTNUKEWARNING: u16 = 0x4000;

    let mut flags = FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_ALLOWUNDO;
    if !recyclable {
        // Partially overrides FOF_NOCONFIRMATION: Windows asks only when the
        // entry is about to be destroyed rather than recycled.
        flags |= FOF_WANTNUKEWARNING;
    }

    let from = shell_wide_path(target);

    let mut operation = ShFileOpStructW {
        hwnd: null_mut(),
        w_func: FO_DELETE,
        p_from: from.as_ptr(),
        p_to: null(),
        f_flags: flags,
        any_operations_aborted: 0,
        name_mappings: null_mut(),
        progress_title: null(),
    };
    let result = unsafe { SHFileOperationW(&mut operation) };
    if result != 0 {
        return Err(FsError::Io(format!(
            "moving to the recycle bin failed (shell error {result})"
        )));
    }
    if operation.any_operations_aborted != 0 {
        return Err(FsError::Io(
            "moving to the recycle bin was cancelled".to_string(),
        ));
    }
    Ok(())
}

/// Whether the current process can put `target` into the recycle bin.
///
/// The shell needs write access to `$Recycle.Bin\<SID>` on the volume that
/// holds the entry. A low-integrity host cannot write it and the shell then
/// destroys the entry instead, so probe that folder with a short-lived file
/// rather than trusting the shell's return code.
#[cfg(windows)]
fn windows_recycle_available(target: &Path) -> bool {
    let Some(volume) = target.ancestors().last() else {
        return false;
    };
    let Some(sid) = current_user_sid() else {
        return false;
    };
    let bin = volume.join("$Recycle.Bin").join(sid);
    if !bin.is_dir() {
        // The shell creates the per-user folder on the first delete on a fresh
        // volume, so a missing folder alone is not a reason to give up. Only
        // create it when the volume already has a bin root; never fabricate
        // `$Recycle.Bin` on a network share or removable media.
        if !volume.join("$Recycle.Bin").is_dir() || fs::create_dir(&bin).is_err() {
            return false;
        }
    }
    probe_writable(&bin)
}

#[cfg(windows)]
fn probe_writable(dir: &Path) -> bool {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    let probe = dir.join(format!("cobdeck-probe-{}-{nanos}.tmp", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Name of the current user's SID (`S-1-5-21-...`), the folder name the shell
/// uses inside `$Recycle.Bin`.
#[cfg(windows)]
fn current_user_sid() -> Option<String> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(
            process: *mut core::ffi::c_void,
            desired_access: u32,
            token: *mut *mut core::ffi::c_void,
        ) -> i32;
        fn GetTokenInformation(
            token: *mut core::ffi::c_void,
            class: u32,
            info: *mut core::ffi::c_void,
            len: u32,
            used: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut core::ffi::c_void, string: *mut *mut u16) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        fn LocalFree(memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;

    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        // `TOKEN_USER` is a `SID_AND_ATTRIBUTES` (one pointer plus a DWORD)
        // followed by the SID itself, so the buffer carries both. 256 bytes is
        // far more than any account SID needs.
        let mut buffer = [0usize; 32];
        let mut used = 0u32;
        let ok = GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(&buffer) as u32,
            &mut used,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let sid = *buffer.as_ptr().cast::<*mut core::ffi::c_void>();
        let mut string = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut string) == 0 {
            return None;
        }
        let mut len = 0;
        while *string.add(len) != 0 {
            len += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(string, len));
        LocalFree(string.cast());
        Some(value)
    }
}

/// Newest recycle-bin entry of `target`: its deletion time, the `$I` metadata
/// file and the `$R` payload.
#[cfg(windows)]
fn newest_recycle_entry(target: &Path) -> Option<(u64, PathBuf, PathBuf)> {
    let volume = target.ancestors().last()?;
    let recycle_bin = volume.join("$Recycle.Bin");
    let target_key = normalize_recycle_path(&target.to_string_lossy());
    let mut best: Option<(u64, PathBuf, PathBuf)> = None;

    // Listing `$Recycle.Bin` is not granted to every account; when it fails,
    // fall back to the current user's own folder, which the user always owns.
    // Without this fallback every delete looked permanent (and offered no
    // undo) even though the shell had recycled the entry.
    let sid_dirs: Vec<PathBuf> = match fs::read_dir(&recycle_bin) {
        Ok(entries) => entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect(),
        Err(_) => current_user_sid()
            .map(|sid| recycle_bin.join(sid))
            .filter(|path| path.is_dir())
            .into_iter()
            .collect(),
    };
    for sid_path in sid_dirs {
        let Ok(entries) = fs::read_dir(&sid_path) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name
                .get(..2)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("$I"))
            {
                continue;
            }
            let Ok(bytes) = fs::read(entry.path()) else {
                continue;
            };
            let Some((original, deleted)) = parse_recycle_metadata(&bytes) else {
                continue;
            };
            if normalize_recycle_path(&original) != target_key {
                continue;
            }
            let payload = sid_path.join(format!("$R{}", &name[2..]));
            if fs::symlink_metadata(&payload).is_err() {
                continue;
            }
            if best.as_ref().is_none_or(|(newest, _, _)| deleted > *newest) {
                best = Some((deleted, entry.path(), payload));
            }
        }
    }
    best
}

/// Restore a Windows recycle-bin item by reading its `$I` metadata and moving
/// the paired `$R` payload back to the original path. This avoids depending on
/// an interactive shell session, which is not available in every host process.
#[cfg(windows)]
fn restore_windows_trash(target: &Path, relative: &str) -> Result<(), FsError> {
    let Some((_, metadata, payload)) = newest_recycle_entry(target) else {
        return Err(FsError::NotFound(relative.to_string()));
    };
    if existing_entry(target)?.is_some() {
        return Err(FsError::Exists(relative.to_string()));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&payload, target)?;
    let _ = fs::remove_file(metadata);
    Ok(())
}

/// Score a path against a case-insensitive contiguous query.
///
/// Exact filenames win over prefixes, then filename substrings, then path
/// matches. Characters must appear contiguously somewhere in the filename or
/// relative path; arbitrary subsequences such as `mnrs` for `main.rs` are not
/// matches. Lower scores sort first; `None` means no match.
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
    } else if path == query {
        3
    } else if path.contains(&query) {
        100
    } else {
        return None;
    };
    Some(rank * 1000 + (path.len() as i32).min(999))
}

/// Remove the read-only flag so a file this process created can be deleted.
#[cfg(windows)]
fn clear_readonly(path: &Path) {
    if let Ok(metadata) = fs::metadata(path) {
        let mut permissions = metadata.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
}

#[cfg(not(windows))]
fn clear_readonly(_path: &Path) {}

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

/// Detect the text encoding from a byte-order mark. Files without a BOM are
/// treated as UTF-8, which is also what `files.encoding` defaults to.
pub fn detect_encoding(bytes: &[u8]) -> TextEncoding {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        TextEncoding::Utf8Bom
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        TextEncoding::Utf16Le
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        TextEncoding::Utf16Be
    } else {
        TextEncoding::Utf8
    }
}

/// Decode bytes into in-memory text (`\n` line endings, BOM removed).
pub fn decode_text(bytes: &[u8], encoding: TextEncoding) -> String {
    normalize_newlines(&decode_raw(bytes, encoding))
}

/// Detect the original line ending without normalizing the text first.
pub fn detect_eol(bytes: &[u8], encoding: TextEncoding) -> LineEnding {
    LineEnding::detect(decode_raw(bytes, encoding).as_bytes())
}

/// Decode without normalizing line endings, for detecting the original EOL
/// before it is lost.
fn decode_raw(bytes: &[u8], encoding: TextEncoding) -> String {
    match encoding {
        TextEncoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        TextEncoding::Utf8Bom => {
            String::from_utf8_lossy(bytes.get(3..).unwrap_or(&[])).into_owned()
        }
        TextEncoding::Utf16Le => decode_utf16(bytes.get(2..).unwrap_or(&[]), true),
        TextEncoding::Utf16Be => decode_utf16(bytes.get(2..).unwrap_or(&[]), false),
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| {
            if little_endian {
                u16::from_le_bytes([chunk[0], chunk[1]])
            } else {
                u16::from_be_bytes([chunk[0], chunk[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// Encode in-memory text back to disk bytes, restoring the original line
/// ending and byte-order mark.
pub fn encode_text(text: &str, encoding: TextEncoding, eol: LineEnding) -> Vec<u8> {
    let text = apply_line_ending(text, eol);
    match encoding {
        TextEncoding::Utf8 => text.into_bytes(),
        TextEncoding::Utf8Bom => {
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(text.as_bytes());
            bytes
        }
        TextEncoding::Utf16Le => {
            let mut bytes = vec![0xFF, 0xFE];
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes
        }
        TextEncoding::Utf16Be => {
            let mut bytes = vec![0xFE, 0xFF];
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&unit.to_be_bytes());
            }
            bytes
        }
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn apply_line_ending(text: &str, eol: LineEnding) -> String {
    let normalized = normalize_newlines(text);
    match eol {
        LineEnding::Lf => normalized,
        LineEnding::Crlf => normalized.replace('\n', "\r\n"),
        LineEnding::Cr => normalized.replace('\n', "\r"),
    }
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
    fn non_directory_parent_and_missing_trash_entry_are_distinct() {
        let root = temp_dir("entry-kind");
        let fs = LocalFs::new(&root).unwrap();
        fs.create_file("plain").unwrap();
        assert!(matches!(
            fs.list("plain", false),
            Err(FsError::NotADirectory(_))
        ));
        assert!(matches!(
            fs.create_file("plain/child"),
            Err(FsError::NotADirectory(_))
        ));
        assert!(matches!(
            fs.delete_to_trash("absent"),
            Err(FsError::NotFound(_))
        ));
        assert!(root.join("plain").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cancelled_name_walk_stops_before_reading_the_tree() {
        let fs = LocalFs::new(env!("CARGO_MANIFEST_DIR")).expect("crate root");
        let cancel = Cancellation::new();
        cancel.cancel();
        let hits = fs
            .find_with_timeout_cancelled("lib", 10, Duration::from_secs(5), &cancel)
            .expect("find");
        assert!(hits.is_empty(), "a cancelled walk must not return hits");
    }

    #[test]
    fn rejects_traversal_and_absolute_paths() {
        assert!(normalize_rel("../etc/passwd").is_err());
        assert!(normalize_rel("a/../../b").is_err());
        assert!(normalize_rel("/etc/passwd").is_err());
        #[cfg(windows)]
        {
            assert!(normalize_rel("C:\\Windows").is_err());
            assert_eq!(normalize_rel("a\\b/c").unwrap(), "a/b/c");
        }
        #[cfg(not(windows))]
        assert_eq!(normalize_rel("a\\b/c").unwrap(), "a\\b/c");
    }

    #[test]
    fn validates_portable_names() {
        assert!(validate_name("ok.txt").is_ok());
        assert!(validate_name("bad/name").is_err());
        assert!(validate_name("with\nnewline").is_err());
        #[cfg(windows)]
        {
            assert!(validate_name("CON").is_err());
            assert!(validate_name("trailing.").is_err());
            assert!(validate_name("a:b").is_err());
            assert!(validate_name("a?b").is_err());
        }
        // POSIX allows names Win32 reserves; hiding them would make files the
        // user created outside CobDeck inaccessible.
        #[cfg(not(windows))]
        {
            assert!(validate_name("CON").is_ok());
            assert!(validate_name("trailing.").is_ok());
            assert!(validate_name("a:b").is_ok());
            assert!(validate_name("a?b").is_ok());
        }
    }

    #[test]
    fn list_orders_dirs_first_and_hides_hidden_entries() {
        let root = temp_dir("list");
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir(root.join("node_modules")).unwrap();
        fs::write(root.join("b.txt"), "b").unwrap();
        fs::write(root.join("a.txt"), "a").unwrap();
        fs::write(root.join(".hidden"), "h").unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let listing = fs.list("", false).unwrap();
        // The tree mirrors the disk: `node_modules` is listed.
        // Directories stay first, in name order.
        assert_eq!(
            listing
                .entries
                .iter()
                .take(2)
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["node_modules", "src"]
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
        assert_eq!(fs.read_bytes("note.txt").unwrap(), b"hello\n");
        let raw = fs.read_bytes_meta("note.txt").unwrap();
        assert_eq!(raw.bytes, b"hello\n");
        assert_eq!(raw.etag, read.etag);
        assert_eq!(raw.size, read.size);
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

    /// The trash is a per-user folder named after the token SID; the shell
    /// cannot recycle anything when the process cannot write it.
    #[cfg(windows)]
    #[test]
    fn the_recycle_probe_names_the_token_sid_folder() {
        let sid = current_user_sid().expect("current user SID");
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert!(!sid.contains('\\'), "{sid}");
    }

    /// A host without a writable `$Recycle.Bin` must fail the delete instead
    /// of destroying the entry: the UI can then ask before doing something the
    /// system trash could not. A normal Windows host sends the temporary file
    /// to the trash instead; both outcomes are accepted.
    #[cfg(windows)]
    #[test]
    fn delete_reports_what_happened_to_the_entry() {
        let root = temp_dir("trash-outcome");
        let fs = LocalFs::new(&root).unwrap();
        fs.create_file("gone.txt").unwrap();
        let outcome = fs.delete_to_trash("gone.txt");
        if fs.can_recycle() {
            assert!(!root.join("gone.txt").exists());
            assert!(matches!(
                outcome,
                Ok(DeleteOutcome::Recycled) | Ok(DeleteOutcome::Permanent)
            ));
        } else {
            // Fail closed: the entry must still exist and no undo is promised.
            assert!(outcome.is_err());
            assert!(root.join("gone.txt").exists());
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// Delete → restore round trip. The UI only offers "Undo delete" when
    /// `delete_to_trash` reported `Recycled`, so that promise has to hold.
    #[cfg(windows)]
    #[test]
    fn a_recycled_file_can_be_restored() {
        let root = temp_dir("trash-restore");
        let fs = LocalFs::new(&root).unwrap();
        fs::write(root.join("restore-me.txt"), b"keep me\n").unwrap();
        if !fs.can_recycle() {
            // This host refuses `$Recycle.Bin` (low-integrity/sandboxed
            // launch); there is no restore path to exercise.
            let _ = fs::remove_dir_all(root);
            return;
        }

        assert_eq!(
            fs.delete_to_trash("restore-me.txt").unwrap(),
            DeleteOutcome::Recycled
        );
        assert!(!root.join("restore-me.txt").exists());

        fs.restore_from_trash("restore-me.txt").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("restore-me.txt")).unwrap(),
            "keep me\n"
        );
        // Restoring the same entry twice has nothing left to find.
        assert!(fs.restore_from_trash("restore-me.txt").is_err());
        let _ = fs::remove_dir_all(root);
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
    fn listing_and_name_search_include_gitignored_entries() {
        let root = temp_dir("gitignore");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("ignored_dir")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
        fs::write(root.join("debug.log"), "log").unwrap();
        fs::write(root.join("keep.txt"), "keep").unwrap();
        fs::write(root.join("ignored_dir/inside.txt"), "inside").unwrap();
        fs::write(root.join("src/keep.rs"), "fn main() {}").unwrap();
        fs::write(root.join("src/debug.log"), "log").unwrap();
        fs::write(root.join("src/secret.txt"), "secret").unwrap();
        fs::write(root.join("src/.gitignore"), "secret.txt\n").unwrap();

        let fs = LocalFs::new(&root).unwrap();
        let names_of = |listing: Listing| -> Vec<String> {
            listing
                .entries
                .into_iter()
                .map(|entry| entry.name)
                .collect()
        };
        // The FILES listing mirrors the disk: an IDE explorer is not a search
        // view, so `.gitignore` does not remove entries from it.
        let root_names = names_of(fs.list("", true).unwrap());
        assert!(root_names.iter().any(|name| name == "keep.txt"));
        assert!(root_names.iter().any(|name| name == "debug.log"));
        assert!(root_names.iter().any(|name| name == "ignored_dir"));
        let src_names = names_of(fs.list("src", true).unwrap());
        assert!(src_names.iter().any(|name| name == "keep.rs"));
        assert!(src_names.iter().any(|name| name == "debug.log"));
        assert!(src_names.iter().any(|name| name == "secret.txt"));

        // Name search is independent of `.gitignore` too.
        assert!(
            fs.find("inside", 10)
                .unwrap()
                .iter()
                .any(|hit| hit.path == "ignored_dir/inside.txt")
        );
        assert!(
            fs.find("secret", 10)
                .unwrap()
                .iter()
                .any(|hit| hit.path == "src/secret.txt")
        );
        assert!(fs.find("keep", 10).unwrap().len() == 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn settings_excludes_filter_find_but_not_the_listing() {
        let root = temp_dir("exclude");
        fs::create_dir_all(root.join("cache")).unwrap();
        fs::write(root.join("a.tmp"), "tmp").unwrap();
        fs::write(root.join("keep.txt"), "keep").unwrap();
        fs::write(root.join("cache/inside.txt"), "inside").unwrap();
        let mut fs = LocalFs::new(&root).unwrap();
        fs.set_excludes(vec!["*.tmp".to_string(), "cache/".to_string()]);

        // Search/Quick Open exclusions never remove rows from FILES.
        let names: Vec<_> = fs
            .list("", true)
            .unwrap()
            .entries
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert!(names.iter().any(|name| name == "keep.txt"));
        assert!(names.iter().any(|name| name == "a.tmp"));
        assert!(names.iter().any(|name| name == "cache"));
        assert!(fs.find("inside", 10).unwrap().is_empty());
        assert!(fs.find("tmp", 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn detects_and_preserves_utf8_bom_and_crlf() {
        let root = temp_dir("bom");
        let raw = b"\xEF\xBB\xBFfirst\r\nsecond\r\n";
        fs::write(root.join("bom.txt"), raw).unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let content = fs.read_file("bom.txt").unwrap();
        assert_eq!(content.text, "first\nsecond\n");
        assert_eq!(content.encoding, TextEncoding::Utf8Bom);
        assert_eq!(content.eol, LineEnding::Crlf);

        fs.write_file_encoded(
            "bom.txt",
            "first\nchanged\n",
            content.encoding,
            content.eol,
            Some(&content.etag),
            false,
        )
        .unwrap();
        let written = fs::read(root.join("bom.txt")).unwrap();
        assert_eq!(written, b"\xEF\xBB\xBFfirst\r\nchanged\r\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn decodes_and_reencodes_utf16() {
        let root = temp_dir("utf16");
        let mut raw = vec![0xFF, 0xFE];
        for unit in "héllo\r\nworld".encode_utf16() {
            raw.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(root.join("wide.txt"), &raw).unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let content = fs.read_file("wide.txt").unwrap();
        assert_eq!(content.text, "héllo\nworld");
        assert_eq!(content.encoding, TextEncoding::Utf16Le);
        assert_eq!(content.eol, LineEnding::Crlf);

        fs.write_file_encoded(
            "wide.txt",
            "héllo\nwide",
            content.encoding,
            content.eol,
            Some(&content.etag),
            false,
        )
        .unwrap();
        let written = fs::read(root.join("wide.txt")).unwrap();
        assert_eq!(detect_encoding(&written), TextEncoding::Utf16Le);
        assert_eq!(decode_text(&written, TextEncoding::Utf16Le), "héllo\nwide");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stat_reports_kind_size_and_children() {
        let root = temp_dir("stat");
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/a.txt"), "abc").unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let file = fs.stat("dir/a.txt").unwrap();
        assert_eq!(file.kind, EntryKind::File);
        assert_eq!(file.size, Some(3));
        let dir = fs.stat("dir").unwrap();
        assert_eq!(dir.kind, EntryKind::Dir);
        assert!(dir.has_children);
        assert!(matches!(fs.stat("missing"), Err(FsError::NotFound(_))));
        let _ = fs::remove_dir_all(root);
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

    /// Create a symbolic link, returning `false` when the host refuses (Windows
    /// without Developer Mode or the symlink privilege).
    fn try_symlink(source: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(source, link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(source, link).is_ok()
        }
    }

    fn try_symlink_dir(source: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(source, link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(source, link).is_ok()
        }
    }

    #[test]
    fn mutations_do_not_follow_a_symlink() {
        let root = temp_dir("symlink-mutate");
        fs::create_dir(root.join("real")).unwrap();
        fs::write(root.join("real/keep.txt"), "keep").unwrap();
        fs::write(root.join("target.txt"), "keep").unwrap();
        let fs = LocalFs::new(&root).unwrap();
        if !try_symlink(&root.join("target.txt"), &root.join("link.txt")) {
            let _ = fs::remove_dir_all(root);
            return;
        }

        // Deleting a link removes the link, never its target.
        fs.delete("link.txt", false).unwrap();
        assert!(!root.join("link.txt").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("target.txt")).unwrap(),
            "keep"
        );

        // Renaming a link moves the link and leaves the target in place.
        assert!(try_symlink(
            &root.join("target.txt"),
            &root.join("link.txt")
        ));
        fs.rename("link.txt", "moved.txt").unwrap();
        assert!(!root.join("link.txt").exists());
        assert!(
            fs::symlink_metadata(root.join("moved.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(root.join("target.txt")).unwrap(),
            "keep"
        );

        // Copying a link is refused instead of copying the target's bytes.
        assert!(matches!(
            fs.copy("moved.txt", "copy.txt"),
            Err(FsError::Unsupported(_))
        ));
        assert!(!root.join("copy.txt").exists());

        // A link to a directory is deleted as a link, never recursively.
        if try_symlink_dir(&root.join("real"), &root.join("dirlink")) {
            fs.delete("dirlink", true).unwrap();
            assert!(!root.join("dirlink").exists());
            assert_eq!(
                std::fs::read_to_string(root.join("real/keep.txt")).unwrap(),
                "keep"
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn raw_byte_writes_roundtrip_without_decoding() {
        let root = temp_dir("write-bytes");
        let fs = LocalFs::new(&root).unwrap();
        let bytes = [0u8, 159, 146, 150, b'\n', 255];
        fs.write_bytes("blob.bin", &bytes).unwrap();
        assert_eq!(std::fs::read(root.join("blob.bin")).unwrap(), bytes);
        assert_eq!(fs.stat("blob.bin").unwrap().size, Some(bytes.len() as u64));
        // A second write replaces the target instead of appending, and leaves
        // no temporary file behind.
        fs.write_bytes("blob.bin", b"short").unwrap();
        assert_eq!(std::fs::read(root.join("blob.bin")).unwrap(), b"short");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn failed_save_keeps_the_original_bytes() {
        let root = temp_dir("save-failure");
        fs::write(root.join("a.txt"), "original").unwrap();
        let fs = LocalFs::new(&root).unwrap();
        let content = fs.read_file("a.txt").unwrap();

        // A read-only target cannot be replaced by the rename; the save must
        // fail without destroying what was there.
        let mut permissions = fs::metadata(root.join("a.txt")).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(root.join("a.txt"), permissions).unwrap();

        let result =
            fs.write_file_encoded("a.txt", "new", content.encoding, content.eol, None, true);
        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "original"
        );

        let mut permissions = fs::metadata(root.join("a.txt")).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(root.join("a.txt"), permissions).unwrap();
        // The temp file must not be left behind.
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            1,
            "a failed save left a temporary file behind"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn parses_recycle_bin_metadata_and_normalizes_paths() {
        let path = r"D:\workspace\cob-deck\target\tmp\deleted.txt";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&2u64.to_le_bytes());
        bytes.extend_from_slice(&17u64.to_le_bytes());
        bytes.extend_from_slice(&1_700_000_000u64.to_le_bytes());
        let units: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        bytes.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for unit in units {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            parse_recycle_metadata(&bytes),
            Some((path.to_string(), 1_700_000_000))
        );

        assert_eq!(
            normalize_recycle_path(r"\\?\D:\WORK\Cob-Deck\note.txt"),
            normalize_recycle_path(r"d:/work/cob-deck/note.txt")
        );
        assert_ne!(
            normalize_recycle_path(r"D:\work\note.txt"),
            normalize_recycle_path(r"D:\work\other.txt")
        );
    }

    #[cfg(windows)]
    #[test]
    fn shell_path_drops_the_verbatim_prefix_and_double_terminates() {
        let wide = shell_wide_path(Path::new(r"\\?\D:\work\cob-deck\note.txt"));
        let text = String::from_utf16_lossy(&wide[..wide.len() - 2]);
        assert_eq!(text, r"D:\work\cob-deck\note.txt");
        assert_eq!(&wide[wide.len() - 2..], &[0, 0]);

        let wide = shell_wide_path(Path::new(r"\\?\UNC\server\share\note.txt"));
        let text = String::from_utf16_lossy(&wide[..wide.len() - 2]);
        assert_eq!(text, r"\\server\share\note.txt");
    }

    #[test]
    fn find_requires_a_contiguous_match() {
        let root = temp_dir("find-contiguous");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("tmp/xtest_pending")).unwrap();
        fs::create_dir_all(root.join("lib/utils/hvg_scripts/xtest/web")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(
            root.join("tmp/xtest_pending/xtest_pending_20261209.jsonl.replay.20261209_190659.sent"),
            "",
        )
        .unwrap();
        fs::write(
            root.join("lib/utils/hvg_scripts/xtest/web/xtest_net.py"),
            "",
        )
        .unwrap();
        fs::write(root.join(".gitignore"), "lib/\n").unwrap();
        let fs = LocalFs::new(&root).unwrap();

        // A subsequence is not a filename match.
        assert!(fs.find("mnrs", 10).unwrap().is_empty());

        // A full filename matches only the actual file, not a path whose
        // characters can be picked out as a fuzzy subsequence.
        let hits = fs.find("xtest_net.py", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "lib/utils/hvg_scripts/xtest/web/xtest_net.py");

        // Prefix matching still supports partial filename queries.
        let hits = fs.find("xtest_net", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "lib/utils/hvg_scripts/xtest/web/xtest_net.py");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn find_includes_gitignored_filenames() {
        let root = temp_dir("find-gitignore");
        fs::create_dir_all(root.join("tmp")).unwrap();
        fs::write(root.join(".gitignore"), "tmp/\n").unwrap();
        fs::write(root.join("tmp/xtest_net.py"), "").unwrap();
        let fs = LocalFs::new(&root).unwrap();

        let hits = fs.find("xtest_net", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits.iter().any(|hit| hit.path == "tmp/xtest_net.py"));
        let _ = std::fs::remove_dir_all(root);
    }
}
