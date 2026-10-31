//! Remote workspace filesystem over the SFTP subsystem of a shared SSH control
//! connection. Paths at this API are workspace-relative; the root is resolved
//! once with the server's `realpath`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use cob_ssh::SshControl;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::FileType;
use tokio::io::AsyncWriteExt;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Debug)]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub kind: RemoteKind,
    pub size: Option<u64>,
    pub mtime: Option<u64>,
    pub has_children: bool,
}

#[derive(Clone, Debug)]
pub struct RemoteListing {
    pub path: String,
    pub abs_path: String,
    pub entries: Vec<RemoteEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub struct RemoteFile {
    pub path: String,
    pub abs_path: String,
    pub bytes: Vec<u8>,
    pub text: String,
    pub size: u64,
    pub mtime: u64,
    pub binary: bool,
    pub image: bool,
    pub truncated: bool,
    pub encoding: cob_fs::TextEncoding,
    pub eol: cob_fs::LineEnding,
    /// `mtime-size` fingerprint used as a write precondition.
    pub etag: String,
}

#[derive(Clone, Debug)]
pub struct RemoteStat {
    pub path: String,
    pub kind: RemoteKind,
    pub size: Option<u64>,
    pub mtime: Option<u64>,
}

#[derive(Debug)]
pub enum RemoteFsError {
    BadPath(String),
    NotFound(String),
    IsDirectory(String),
    TooLarge(String),
    Exists(String),
    Conflict { current_etag: String },
    Sftp(String),
}

impl std::fmt::Display for RemoteFsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadPath(path) => write!(f, "invalid remote path: {path}"),
            Self::NotFound(path) => write!(f, "remote path not found: {path}"),
            Self::IsDirectory(path) => write!(f, "remote path is a directory: {path}"),
            Self::TooLarge(path) => write!(f, "remote file is too large: {path}"),
            Self::Exists(path) => write!(f, "remote target already exists: {path}"),
            Self::Conflict { current_etag } => {
                write!(f, "remote file changed on disk (etag {current_etag})")
            }
            Self::Sftp(error) => write!(f, "SFTP error: {error}"),
        }
    }
}

impl std::error::Error for RemoteFsError {}

impl From<russh_sftp::client::error::Error> for RemoteFsError {
    fn from(error: russh_sftp::client::error::Error) -> Self {
        Self::Sftp(error.to_string())
    }
}

impl From<std::io::Error> for RemoteFsError {
    fn from(error: std::io::Error) -> Self {
        Self::Sftp(error.to_string())
    }
}

/// A directory suggestion for the remote workspace picker. Paths are absolute
/// POSIX paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDirEntry {
    pub name: String,
    pub path: String,
}

/// List the directories directly inside `dir`. Sibling files are ignored: the
/// picker only helps choose a workspace root. The result is sorted like the
/// file tree (case-insensitive by name) and capped so a huge directory cannot
/// stall the dialog.
pub async fn list_remote_dirs(
    control: &SshControl,
    dir: &str,
) -> anyhow::Result<Vec<RemoteDirEntry>> {
    let dir = canonical_remote_dir(control, dir).await?;
    let sftp = control.sftp().await?;
    let mut entries = Vec::new();
    for entry in sftp.read_dir(&dir).await? {
        let name = entry.file_name();
        if name == "." || name == ".." || !entry.file_type().is_dir() {
            continue;
        }
        if entries.len() >= 2000 {
            break;
        }
        entries.push(RemoteDirEntry {
            path: join_abs(&dir, &name),
            name,
        });
    }
    entries.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(entries)
}

/// Resolve an absolute remote path to the server's canonical spelling and
/// check that it is a directory. This is the validation step used before a
/// remote workspace is added, so the stored root matches what the remote shell
/// and SFTP see.
pub async fn canonical_remote_dir(control: &SshControl, dir: &str) -> anyhow::Result<String> {
    if !dir.starts_with('/') || dir.contains('\0') {
        anyhow::bail!("remote path must be absolute: {dir}");
    }
    let sftp = control.sftp().await?;
    let canonical = sftp
        .canonicalize(dir)
        .await
        .map_err(|error| anyhow::anyhow!("cannot resolve remote path {dir}: {error}"))?;
    let metadata = sftp
        .metadata(&canonical)
        .await
        .map_err(|error| anyhow::anyhow!("cannot read remote path {canonical}: {error}"))?;
    if !metadata.file_type().is_dir() {
        anyhow::bail!("remote path is not a directory: {canonical}");
    }
    Ok(canonical)
}

fn join_abs(base: &str, name: &str) -> String {
    if base == "/" {
        format!("/{name}")
    } else {
        format!("{}/{name}", base.trim_end_matches('/'))
    }
}

#[derive(Clone)]
pub struct RemoteFs {
    control: SshControl,
    root: String,
    /// Extra gitignore-style exclusions from settings. `.gitignore` files are
    /// not fetched over SFTP; the remote listing applies these patterns and
    /// the hard-coded dependency directories only.
    excludes: Vec<String>,
}

impl RemoteFs {
    /// Resolve the workspace root once. `root` should be an absolute POSIX path
    /// (normally the output of `pwd` on the remote shell).
    pub async fn connect(control: SshControl, root: impl Into<String>) -> anyhow::Result<Self> {
        let root = root.into();
        if !root.starts_with('/') {
            anyhow::bail!("remote workspace root must be absolute: {root}");
        }
        let sftp = control.sftp().await?;
        let root = sftp
            .canonicalize(&root)
            .await
            .map_err(|error| anyhow::anyhow!("cannot resolve remote root {root}: {error}"))?;
        let metadata = sftp
            .metadata(&root)
            .await
            .map_err(|error| anyhow::anyhow!("cannot stat remote root {root}: {error}"))?;
        if !metadata.file_type().is_dir() {
            anyhow::bail!("remote workspace root is not a directory: {root}");
        }
        Ok(Self {
            control,
            root,
            excludes: Vec::new(),
        })
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn set_excludes(&mut self, excludes: Vec<String>) {
        self.excludes = excludes
            .into_iter()
            .map(|pattern| pattern.trim().to_string())
            .filter(|pattern| !pattern.is_empty())
            .collect();
    }

    pub async fn list(
        &self,
        relative: &str,
        show_hidden: bool,
    ) -> Result<RemoteListing, RemoteFsError> {
        let (path, abs) = self.resolve_read(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.metadata(&abs).await?;
        if !metadata.file_type().is_dir() {
            return Err(RemoteFsError::BadPath(path));
        }
        let mut entries = Vec::new();
        let mut truncated = false;
        let matcher = if self.excludes.is_empty() {
            None
        } else {
            let mut builder = ignore::gitignore::GitignoreBuilder::new("");
            for pattern in &self.excludes {
                let _ = builder.add_line(None, pattern);
            }
            builder.build().ok()
        };
        for entry in sftp.read_dir(&abs).await? {
            let name = entry.file_name();
            if name == ".git" || name == ".hg" || name == ".svn" {
                continue;
            }
            let file_type = entry.file_type();
            let is_dir = file_type.is_dir();
            if is_dir && IGNORE_DIRS.iter().any(|ignored| ignored == &name) {
                continue;
            }
            let relative = join_rel(&path, &name);
            if matcher.as_ref().is_some_and(|matcher| {
                matcher
                    .matched_path_or_any_parents(&relative, is_dir)
                    .is_ignore()
            }) {
                continue;
            }
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if entries.len() >= 2000 {
                truncated = true;
                break;
            }
            let metadata = entry.metadata();
            let kind = match file_type {
                FileType::Dir => RemoteKind::Dir,
                FileType::File => RemoteKind::File,
                FileType::Symlink => RemoteKind::Symlink,
                FileType::Other => RemoteKind::Other,
            };
            entries.push(RemoteEntry {
                name: name.clone(),
                path: join_rel(&path, &name),
                kind,
                size: (kind == RemoteKind::File).then_some(metadata.len()),
                mtime: metadata.modified().ok().and_then(to_secs),
                has_children: is_dir,
            });
        }
        entries.sort_by(|left, right| {
            let left_dir = left.kind == RemoteKind::Dir;
            let right_dir = right.kind == RemoteKind::Dir;
            right_dir
                .cmp(&left_dir)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(RemoteListing {
            path,
            abs_path: abs,
            entries,
            truncated,
        })
    }

    pub async fn read_file(&self, relative: &str) -> Result<RemoteFile, RemoteFsError> {
        let (path, abs) = self.resolve_read(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.metadata(&abs).await?;
        if metadata.file_type().is_dir() {
            return Err(RemoteFsError::IsDirectory(path));
        }
        if metadata.len() > READ_LIMIT {
            return Err(RemoteFsError::TooLarge(path));
        }
        let bytes = sftp.read(&abs).await?;
        let size = metadata.len();
        let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
        let extension = abs
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
            .unwrap_or_default();
        let image = is_image_extension(&extension);
        let encoding = cob_fs::detect_encoding(&bytes);
        let binary = image
            || match encoding {
                cob_fs::TextEncoding::Utf8 | cob_fs::TextEncoding::Utf8Bom => looks_binary(&bytes),
                cob_fs::TextEncoding::Utf16Le | cob_fs::TextEncoding::Utf16Be => {
                    looks_binary(cob_fs::decode_text(&bytes, encoding).as_bytes())
                }
            };
        let truncated = bytes.len() > TEXT_LIMIT;
        let slice = &bytes[..bytes.len().min(TEXT_LIMIT)];
        let eol = cob_fs::detect_eol(slice, encoding);
        let text = if binary {
            String::new()
        } else {
            cob_fs::decode_text(slice, encoding)
        };
        let etag = format!("{mtime}-{size}");
        Ok(RemoteFile {
            path,
            abs_path: abs,
            bytes,
            text,
            size,
            mtime,
            binary,
            image,
            truncated,
            encoding,
            eol,
            etag,
        })
    }

    /// Metadata for one remote entry.
    pub async fn stat(&self, relative: &str) -> Result<RemoteStat, RemoteFsError> {
        let (path, abs) = self.resolve_read(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.symlink_metadata(&abs).await?;
        let file_type = metadata.file_type();
        let kind = match file_type {
            FileType::Dir => RemoteKind::Dir,
            FileType::File => RemoteKind::File,
            FileType::Symlink => RemoteKind::Symlink,
            FileType::Other => RemoteKind::Other,
        };
        Ok(RemoteStat {
            path,
            kind,
            size: (kind == RemoteKind::File).then_some(metadata.len()),
            mtime: metadata.modified().ok().and_then(to_secs),
        })
    }

    /// Atomic-ish save: write a sibling temp file, then rename it over the
    /// target. SFTP rename semantics differ between servers, so remove the
    /// target first if it exists.
    pub async fn write_file(&self, relative: &str, bytes: &[u8]) -> Result<(), RemoteFsError> {
        self.write_bytes(relative, bytes, None).await.map(|_| ())
    }

    /// Encode text with the file's original encoding and line ending, then
    /// write it. `expected_etag` enables the same conflict detection the local
    /// backend offers: a stale editor cannot overwrite a remote change.
    pub async fn write_file_encoded(
        &self,
        relative: &str,
        text: &str,
        encoding: cob_fs::TextEncoding,
        eol: cob_fs::LineEnding,
        expected_etag: Option<&str>,
    ) -> Result<String, RemoteFsError> {
        let bytes = cob_fs::encode_text(text, encoding, eol);
        self.write_bytes(relative, &bytes, expected_etag).await
    }

    async fn write_bytes(
        &self,
        relative: &str,
        bytes: &[u8],
        expected_etag: Option<&str>,
    ) -> Result<String, RemoteFsError> {
        let (rel, target) = self.resolve_parent(relative).await?;
        let parent = target
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_string())
            .ok_or_else(|| RemoteFsError::BadPath(rel.clone()))?;
        let temp = format!(
            "{parent}/.{}-tmp-{}-{}",
            cob_brand::SLUG,
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let sftp = self.sftp().await?;
        let exists = sftp.try_exists(&target).await.unwrap_or(false);
        if let Some(expected) = expected_etag {
            if !exists {
                return Err(RemoteFsError::NotFound(rel));
            }
            let metadata = sftp.metadata(&target).await?;
            let current = remote_etag(&metadata);
            if current != expected {
                return Err(RemoteFsError::Conflict {
                    current_etag: current,
                });
            }
        }
        let result = async {
            let mut file = sftp.create(&temp).await?;
            file.write_all(bytes).await?;
            file.flush().await?;
            drop(file);
            if sftp.try_exists(&target).await.unwrap_or(false) {
                let _ = sftp.remove_file(&target).await;
            }
            sftp.rename(&temp, &target).await?;
            Ok::<(), RemoteFsError>(())
        }
        .await;
        if result.is_err() {
            let _ = sftp.remove_file(&temp).await;
        }
        result?;
        let metadata = sftp.metadata(&target).await?;
        Ok(remote_etag(&metadata))
    }

    pub async fn create_dir(&self, relative: &str) -> Result<(), RemoteFsError> {
        let (_rel, target) = self.resolve_parent(relative).await?;
        let sftp = self.sftp().await?;
        sftp.create_dir(target).await?;
        Ok(())
    }

    /// Copy a file or an entire directory tree. Symlinks are skipped, matching
    /// the local backend: following a link inside the source could import data
    /// outside the workspace.
    pub async fn copy(&self, from: &str, to: &str) -> Result<(), RemoteFsError> {
        let (_from_rel, source) = self.resolve_read(from).await?;
        let (to_rel, target) = self.resolve_parent(to).await?;
        if source == target {
            return Ok(());
        }
        if target.starts_with(&format!("{source}/")) {
            return Err(RemoteFsError::BadPath(to_rel));
        }
        let sftp = self.sftp().await?;
        if sftp.try_exists(&target).await.unwrap_or(false) {
            return Err(RemoteFsError::Exists(to_rel));
        }
        let metadata = sftp.symlink_metadata(&source).await?;
        self.copy_inner(&sftp, &source, &target, &metadata).await
    }

    async fn copy_inner(
        &self,
        sftp: &std::sync::Arc<SftpSession>,
        source: &str,
        target: &str,
        metadata: &russh_sftp::protocol::FileAttributes,
    ) -> Result<(), RemoteFsError> {
        if metadata.file_type().is_symlink() {
            return Ok(());
        }
        if metadata.file_type().is_dir() {
            sftp.create_dir(target).await?;
            for entry in sftp.read_dir(source).await? {
                let name = entry.file_name();
                let child_target = format!("{target}/{name}");
                let child_metadata = entry.metadata();
                Box::pin(self.copy_inner(
                    sftp,
                    &format!("{source}/{name}"),
                    &child_target,
                    &child_metadata,
                ))
                .await?;
            }
            return Ok(());
        }
        let bytes = sftp.read(source).await?;
        let mut file = sftp.create(target).await?;
        file.write_all(&bytes).await?;
        file.flush().await?;
        Ok(())
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), RemoteFsError> {
        let (_from_rel, source) = self.resolve_read(from).await?;
        let (_to_rel, target) = self.resolve_parent(to).await?;
        if source == target {
            return Ok(());
        }
        let sftp = self.sftp().await?;
        if sftp.try_exists(&target).await.unwrap_or(false) {
            return Err(RemoteFsError::Sftp(format!(
                "remote target already exists: {target}"
            )));
        }
        sftp.rename(source, target).await?;
        Ok(())
    }

    pub async fn delete_file(&self, relative: &str) -> Result<(), RemoteFsError> {
        let (_rel, target) = self.resolve_read(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.symlink_metadata(&target).await?;
        if metadata.file_type().is_dir() {
            return Err(RemoteFsError::BadPath(relative.to_string()));
        }
        sftp.remove_file(target).await?;
        Ok(())
    }

    pub async fn delete_dir(&self, relative: &str) -> Result<(), RemoteFsError> {
        self.delete(relative, true).await
    }

    /// Delete a file, or a directory when `recursive` is set. Without
    /// `recursive` a non-empty directory fails with the server's error, which
    /// is the same rule the local backend applies.
    pub async fn delete(&self, relative: &str, recursive: bool) -> Result<(), RemoteFsError> {
        let (rel, target) = self.resolve_read(relative).await?;
        if rel.is_empty() {
            return Err(RemoteFsError::BadPath(rel));
        }
        let sftp = self.sftp().await?;
        let metadata = sftp.symlink_metadata(&target).await?;
        if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
            sftp.remove_file(target).await?;
            return Ok(());
        }
        if recursive {
            self.delete_tree(&sftp, &target).await?;
        } else {
            sftp.remove_dir(target).await?;
        }
        Ok(())
    }

    async fn delete_tree(
        &self,
        sftp: &std::sync::Arc<SftpSession>,
        target: &str,
    ) -> Result<(), RemoteFsError> {
        for entry in sftp.read_dir(target).await? {
            let child = format!("{target}/{}", entry.file_name());
            if entry.file_type().is_dir() && !entry.file_type().is_symlink() {
                Box::pin(self.delete_tree(sftp, &child)).await?;
            } else {
                sftp.remove_file(&child).await?;
            }
        }
        sftp.remove_dir(target).await?;
        Ok(())
    }

    async fn sftp(&self) -> Result<std::sync::Arc<SftpSession>, RemoteFsError> {
        self.control
            .sftp()
            .await
            .map_err(|error| RemoteFsError::Sftp(format!("{error:#}")))
    }

    async fn resolve_read(&self, relative: &str) -> Result<(String, String), RemoteFsError> {
        let rel = normalize_rel(relative)?;
        let abs = self.absolute(&rel);
        let sftp = self.sftp().await?;
        let canonical = sftp
            .canonicalize(&abs)
            .await
            .map_err(|_| RemoteFsError::NotFound(rel.clone()))?;
        if !is_inside(&self.root, &canonical) {
            return Err(RemoteFsError::BadPath(rel));
        }
        Ok((rel, canonical))
    }

    async fn resolve_parent(&self, relative: &str) -> Result<(String, String), RemoteFsError> {
        let rel = normalize_rel(relative)?;
        if rel.is_empty() {
            return Err(RemoteFsError::BadPath(rel));
        }
        let (parent_rel, name) = rel
            .rsplit_once('/')
            .map(|(parent, name)| (parent.to_string(), name.to_string()))
            .unwrap_or_else(|| (String::new(), rel.clone()));
        if name.is_empty() {
            return Err(RemoteFsError::BadPath(rel));
        }
        let parent = if parent_rel.is_empty() {
            self.root.clone()
        } else {
            let sftp = self.sftp().await?;
            sftp.canonicalize(self.absolute(&parent_rel))
                .await
                .map_err(|_| RemoteFsError::NotFound(parent_rel.clone()))?
        };
        if !is_inside(&self.root, &parent) {
            return Err(RemoteFsError::BadPath(rel));
        }
        Ok((rel, format!("{}/{}", parent.trim_end_matches('/'), name)))
    }

    fn absolute(&self, relative: &str) -> String {
        if relative.is_empty() {
            self.root.clone()
        } else {
            format!("{}/{}", self.root.trim_end_matches('/'), relative)
        }
    }
}

pub fn normalize_rel(path: &str) -> Result<String, RemoteFsError> {
    if path.contains('\0') {
        return Err(RemoteFsError::BadPath(path.to_string()));
    }
    let text = path.replace('\\', "/");
    if text.starts_with('/') {
        return Err(RemoteFsError::BadPath(path.to_string()));
    }
    let mut parts = Vec::new();
    for part in text.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(RemoteFsError::BadPath(path.to_string()));
        }
        if part.chars().any(|ch| ch.is_control()) {
            return Err(RemoteFsError::BadPath(path.to_string()));
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

pub fn join_rel(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else {
        format!("{base}/{name}")
    }
}

fn is_inside(root: &str, candidate: &str) -> bool {
    candidate == root
        || candidate
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Remote files do not have a content hash without a full read, so the write
/// precondition uses the same `mtime-size` pair that `RemoteFile` exposes.
fn remote_etag(metadata: &russh_sftp::protocol::FileAttributes) -> String {
    let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
    format!("{mtime}-{}", metadata.len())
}

fn to_secs(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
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

fn is_image_extension(extension: &str) -> bool {
    matches!(
        extension,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_remote_paths() {
        assert_eq!(normalize_rel("src/main.rs").unwrap(), "src/main.rs");
        assert_eq!(normalize_rel("src\\main.rs").unwrap(), "src/main.rs");
        assert_eq!(normalize_rel("./src//main.rs").unwrap(), "src/main.rs");
        assert!(normalize_rel("../etc").is_err());
        assert!(normalize_rel("/etc/passwd").is_err());
        assert!(normalize_rel("a/../../b").is_err());
    }

    #[test]
    fn containment_requires_separator() {
        assert!(is_inside("/home/dev", "/home/dev"));
        assert!(is_inside("/home/dev", "/home/dev/src"));
        assert!(!is_inside("/home/dev", "/home/dev2"));
        assert!(!is_inside("/home/dev", "/home/other"));
    }

    #[test]
    fn absolute_child_paths_keep_a_single_separator() {
        assert_eq!(join_abs("/", "home"), "/home");
        assert_eq!(join_abs("/home/dev", "work"), "/home/dev/work");
        assert_eq!(join_abs("/home/dev/", "work"), "/home/dev/work");
    }

    #[test]
    fn binary_and_image_detection() {
        assert!(looks_binary(&[0, 1, 2]));
        assert!(!looks_binary(b"plain text\n"));
        assert!(is_image_extension("PNG".to_ascii_lowercase().as_str()));
    }
}
