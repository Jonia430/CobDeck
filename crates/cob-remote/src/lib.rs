//! Remote workspace filesystem over the SFTP subsystem of a shared SSH control
//! connection. Paths at this API are workspace-relative; the root is resolved
//! once with the server's `realpath`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use cob_fsops::{
    DestinationPolicy, FsOps, MutationKind, MutationProblem, MutationRequest, WriteDecision,
};
use cob_ssh::SshControl;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Best-effort removal of a destination left half-written by a failed copy.
async fn remove_remote_tree(sftp: &SftpSession, path: &str) -> Result<(), RemoteFsError> {
    let Ok(metadata) = sftp.symlink_metadata(path).await else {
        return Ok(());
    };
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        for entry in sftp.read_dir(path).await? {
            let child = format!("{path}/{}", entry.file_name());
            Box::pin(remove_remote_tree(sftp, &child)).await?;
        }
        sftp.remove_dir(path).await?;
    } else {
        sftp.remove_file(path).await?;
    }
    Ok(())
}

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

fn remote_kind(file_type: FileType) -> RemoteKind {
    match file_type {
        FileType::Dir => RemoteKind::Dir,
        FileType::File => RemoteKind::File,
        FileType::Symlink => RemoteKind::Symlink,
        FileType::Other => RemoteKind::Other,
    }
}

/// Whether a `READDIR` reply actually carried usable attributes.
///
/// SFTP servers may answer with a bare name list. `russh-sftp` maps absent
/// fields to `None`, which makes the type `Other`, the size `0` and the mtime
/// unknown. Such an entry has to be re-read with `LSTAT` before it is shown.
fn attrs_are_incomplete(attrs: &FileAttributes) -> bool {
    attrs.permissions.is_none() || (attrs.file_type().is_file() && attrs.size.is_none())
}

/// Re-read attributes the listing did not provide.
///
/// `symlink_metadata` describes the entry itself, matching what a `READDIR`
/// attribute set describes; following a link here could show the link as its
/// target.
async fn entry_attrs(sftp: &SftpSession, abs: &str, listed: FileAttributes) -> FileAttributes {
    if !attrs_are_incomplete(&listed) {
        return listed;
    }
    match sftp.symlink_metadata(abs).await {
        Ok(attrs) => attrs,
        // Keep the listed attributes when even the fallback fails; the entry
        // is still shown (as `Other`) instead of disappearing.
        Err(_) => listed,
    }
}

/// Whether `abs` has at least one child.
///
/// `russh-sftp` reads the whole directory before returning its iterator (the
/// crate exposes no "read one NAME packet" call), so this is a complete
/// listing rather than a one-entry probe. That is still the only way to answer
/// over the protocol, and it matches the local backend's
/// `fs::read_dir(...).next()` check.
async fn directory_has_children(sftp: &SftpSession, abs: &str) -> bool {
    sftp.read_dir(abs)
        .await
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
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
    Conflict {
        current_etag: String,
        mtime: u64,
        size: u64,
    },
    /// The transfer was cancelled by the user; no error banner is needed.
    Cancelled,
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
            Self::Conflict { current_etag, .. } => {
                write!(f, "remote file changed on disk (etag {current_etag})")
            }
            Self::Cancelled => write!(f, "transfer cancelled"),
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
    /// Extra gitignore-style exclusions from settings, applied before any
    /// `.gitignore` rule. `.gitignore` and `.git/info/exclude` are fetched
    /// over SFTP while listing a directory.
    excludes: Vec<String>,
}

/// One `.gitignore` source. `base` is the workspace-relative directory the
/// patterns belong to; git matches patterns relative to that directory and a
/// deeper file overrides a shallower one.
struct IgnoreRule {
    base: String,
    matcher: ignore::gitignore::Gitignore,
}

impl IgnoreRule {
    /// `Some(true)` ignores, `Some(false)` explicitly un-ignores, `None` means
    /// this file has no opinion about the path.
    fn decision(&self, relative: &str, is_dir: bool) -> Option<bool> {
        let path = if self.base.is_empty() {
            relative
        } else {
            relative
                .strip_prefix(self.base.as_str())?
                .strip_prefix('/')?
        };
        match self.matcher.matched(std::path::Path::new(path), is_dir) {
            ignore::Match::Ignore(_) => Some(true),
            ignore::Match::Whitelist(_) => Some(false),
            ignore::Match::None => None,
        }
    }
}

/// Parse one `.gitignore`/`exclude` file. Patterns are stored relative to
/// `base`, so the matcher itself is built at the filesystem root.
fn parse_ignore_rule(base: &str, contents: &str) -> Option<IgnoreRule> {
    let mut builder = ignore::gitignore::GitignoreBuilder::new("");
    for line in contents.lines() {
        let _ = builder.add_line(None, line);
    }
    builder.build().ok().map(|matcher| IgnoreRule {
        base: base.to_string(),
        matcher,
    })
}

/// Read one ignore file over SFTP. A missing or unreadable file is normal and
/// must not fail the directory listing.
async fn read_ignore_rule(sftp: &SftpSession, base: &str, abs: &str) -> Option<IgnoreRule> {
    let bytes = sftp.read(abs).await.ok()?;
    parse_ignore_rule(base, &String::from_utf8_lossy(&bytes))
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

    /// The connection behind this filesystem. Remote search and the folder
    /// picker run shell commands on it; every call opens its own channel.
    pub fn control(&self) -> &SshControl {
        &self.control
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// Set the settings-level excludes applied to [`Self::list`].
    ///
    /// Patterns use gitignore syntax and are matched against workspace-relative
    /// paths, before `.gitignore` rules. The desktop shell should call this when
    /// it builds the remote filesystem and again whenever
    /// `settings.search.exclude`/`settings.explorer.exclude` changes; an empty
    /// list clears the filter. [`Self::list_all`] deliberately ignores them
    /// (a move or copy must not drop excluded entries).
    pub fn set_excludes(&mut self, excludes: Vec<String>) {
        self.excludes = excludes
            .into_iter()
            .map(|pattern| pattern.trim().to_string())
            .filter(|pattern| !pattern.is_empty())
            .collect();
    }

    /// `.gitignore` matchers that apply to direct children of `dir`, ordered
    /// from highest to lowest precedence: the directory's own file first, then
    /// each ancestor up to the workspace root, then `.git/info/exclude`.
    /// Missing files are simply absent; a failed read (permissions, a
    /// directory in the way) is treated the same way instead of failing the
    /// whole listing.
    async fn gitignore_rules(&self, dir: &str, sftp: &SftpSession) -> Vec<IgnoreRule> {
        let mut bases = vec![String::new()];
        if !dir.is_empty() {
            let mut current = String::new();
            for part in dir.split('/').filter(|part| !part.is_empty()) {
                current = if current.is_empty() {
                    part.to_string()
                } else {
                    format!("{current}/{part}")
                };
                bases.push(current.clone());
            }
        }
        let mut rules = Vec::new();
        for base in bases.iter().rev() {
            let abs = if base.is_empty() {
                format!("{}/.gitignore", self.root)
            } else {
                format!("{}/{base}/.gitignore", self.root)
            };
            if let Some(rule) = read_ignore_rule(sftp, base, &abs).await {
                rules.push(rule);
            }
        }
        if let Some(rule) =
            read_ignore_rule(sftp, "", &format!("{}/.git/info/exclude", self.root)).await
        {
            rules.push(rule);
        }
        rules
    }

    /// List one directory for the FILES tree.
    ///
    /// `show_ignored` keeps entries the remote `.gitignore` chain and
    /// `.git/info/exclude` cover; when it is set those files are not fetched
    /// at all, which also saves an SFTP round trip per listing.
    ///
    /// The 2,000-entry cap is applied while consuming the listing.
    /// `russh-sftp` has already read the whole directory into memory before
    /// `read_dir` returns (the crate has no incremental `READDIR` API), so the
    /// cap bounds what this function keeps, not what the process allocates.
    /// `RemoteListing::truncated` is surfaced by the panel; fixing the
    /// allocation would require forking the crate.
    pub async fn list(
        &self,
        relative: &str,
        show_hidden: bool,
        show_ignored: bool,
    ) -> Result<RemoteListing, RemoteFsError> {
        let (path, abs) = self.resolve_read(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.metadata(&abs).await?;
        if !metadata.file_type().is_dir() {
            return Err(RemoteFsError::BadPath(path));
        }
        let mut entries = Vec::new();
        let mut truncated = false;
        let ignore_rules = if show_ignored {
            Vec::new()
        } else {
            self.gitignore_rules(&path, &sftp).await
        };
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
            // A listing may omit the long attributes; re-read those entries
            // before deciding what they are.
            let abs_child = join_abs(&abs, &name);
            let attrs = entry_attrs(&sftp, &abs_child, entry.metadata()).await;
            let file_type = attrs.file_type();
            let is_dir = file_type.is_dir();
            if is_dir && IGNORE_DIRS.iter().any(|ignored| ignored == &name) {
                continue;
            }
            let relative = join_rel(&path, &name);
            let settings_ignored = matcher.as_ref().is_some_and(|matcher| {
                matcher
                    .matched_path_or_any_parents(&relative, is_dir)
                    .is_ignore()
            });
            // Settings excludes win; then the nearest `.gitignore` decides,
            // and its answer (ignore or explicit `!` whitelist) is final.
            let gitignored = ignore_rules
                .iter()
                .find_map(|rule| rule.decision(&relative, is_dir))
                .unwrap_or(false);
            if settings_ignored || gitignored {
                continue;
            }
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if entries.len() >= 2000 {
                truncated = true;
                break;
            }
            let kind = remote_kind(file_type);
            // `is_dir` alone shows an expand arrow on empty directories. Ask
            // the server whether there is at least one entry.
            let has_children = is_dir && directory_has_children(&sftp, &abs_child).await;
            entries.push(RemoteEntry {
                name: name.clone(),
                path: join_rel(&path, &name),
                kind,
                size: if kind == RemoteKind::File {
                    attrs.size
                } else {
                    None
                },
                mtime: attrs.modified().ok().and_then(to_secs),
                has_children,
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
        // The file can grow between `metadata` and `read`; never hand a
        // buffer larger than the documented read limit to the editor.
        if bytes.len() as u64 > READ_LIMIT {
            return Err(RemoteFsError::TooLarge(path));
        }
        let size = metadata.len();
        let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
        let extension = abs
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
            .unwrap_or_default();
        let image = is_image_extension(&extension);
        // Decoding and hashing touch the whole read buffer (up to
        // `READ_LIMIT`); the SSH runtime shares a few workers with every pane's
        // channel, so one large file must not stall them.
        let body = tokio::task::spawn_blocking(move || decode_read_body(bytes, image, size))
            .await
            .map_err(|error| {
                RemoteFsError::Sftp(format!("remote read decode task failed: {error}"))
            })?;
        let etag = match body.etag_hash {
            Some(hash) => format!("{mtime}-{size}-{hash}"),
            None => format!("{mtime}-{size}"),
        };
        Ok(RemoteFile {
            path,
            abs_path: abs,
            bytes: body.bytes,
            text: body.text,
            size,
            mtime,
            binary: body.binary,
            image,
            truncated: body.truncated,
            encoding: body.encoding,
            eol: body.eol,
            etag,
        })
    }

    /// Stream one local file into the workspace.
    ///
    /// The target is written through a sibling temp file and renamed, so a
    /// cancelled or failed upload never leaves a partial file under the real
    /// name. `progress` receives the number of bytes written so far.
    pub async fn upload_stream(
        &self,
        source: &std::path::Path,
        relative: &str,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut (dyn FnMut(u64) + Send),
    ) -> Result<(), RemoteFsError> {
        let (rel, target) = self.resolve_parent(relative).await?;
        let parent = target
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_string())
            .ok_or_else(|| RemoteFsError::BadPath(rel.clone()))?;
        let temp = format!("{parent}/{}", self.temp_file_name("upload"));
        let sftp = self.sftp().await?;
        // A replacing upload keeps the target's permissions, like a save does.
        let existing_mode = if sftp.try_exists(&target).await? {
            let metadata = sftp.metadata(&target).await?;
            if metadata.file_type().is_dir() {
                return Err(RemoteFsError::IsDirectory(rel));
            }
            metadata.permissions
        } else {
            None
        };
        let mut input = tokio::fs::File::open(source)
            .await
            .map_err(|error| RemoteFsError::Sftp(error.to_string()))?;
        let result = async {
            let mut file = sftp.create(&temp).await?;
            let mut buffer = vec![0u8; 64 * 1024];
            let mut done = 0u64;
            loop {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(RemoteFsError::Cancelled);
                }
                let read = input
                    .read(&mut buffer)
                    .await
                    .map_err(|error| RemoteFsError::Sftp(error.to_string()))?;
                if read == 0 {
                    break;
                }
                file.write_all(&buffer[..read]).await?;
                done += read as u64;
                progress(done);
            }
            file.flush().await?;
            drop(file);
            if let Some(mode) = existing_mode
                && let Err(error) = sftp
                    .set_metadata(
                        &temp,
                        FileAttributes {
                            permissions: Some(mode),
                            ..FileAttributes::default()
                        },
                    )
                    .await
            {
                log::warn!("could not preserve permissions on {target}: {error}");
            }
            replace_remote_file(&sftp, &temp, &target).await
        }
        .await;
        if result.is_err() {
            let _ = sftp.remove_file(&temp).await;
        }
        result
    }

    /// Stream one remote file to a local path.
    ///
    /// `create_new` keeps a name that appeared after the caller's existence
    /// check from being overwritten, and a cancelled or failed transfer removes
    /// the partial local file again.
    pub async fn download_stream(
        &self,
        relative: &str,
        target: &std::path::Path,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut (dyn FnMut(u64) + Send),
    ) -> Result<(), RemoteFsError> {
        let (rel, abs) = self.resolve_read(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.metadata(&abs).await?;
        if metadata.file_type().is_dir() {
            return Err(RemoteFsError::IsDirectory(rel));
        }
        let mut source = sftp.open(&abs).await?;
        // Open before the transfer block: a pre-existing target must fail
        // without the cleanup below deleting a file this call did not create.
        let mut out = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .await
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::AlreadyExists => {
                    RemoteFsError::Exists(target.display().to_string())
                }
                _ => RemoteFsError::Sftp(format!("{}: {error}", target.display())),
            })?;
        let result = async {
            let mut buffer = vec![0u8; 64 * 1024];
            let mut done = 0u64;
            loop {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(RemoteFsError::Cancelled);
                }
                let read = source.read(&mut buffer).await?;
                if read == 0 {
                    break;
                }
                out.write_all(&buffer[..read]).await.map_err(|error| {
                    RemoteFsError::Sftp(format!("{}: {error}", target.display()))
                })?;
                done += read as u64;
                progress(done);
            }
            out.flush()
                .await
                .map_err(|error| RemoteFsError::Sftp(format!("{}: {error}", target.display())))?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(target).await;
        }
        result
    }

    /// An unfiltered directory listing for recursive transfers.
    ///
    /// [`Self::list`] hides `.git`, dependency directories, ignored patterns
    /// and dotfiles because the FILES panel should; moving a directory must not
    /// silently drop those entries.
    pub async fn list_all(&self, relative: &str) -> Result<Vec<RemoteEntry>, RemoteFsError> {
        let (path, abs) = self.resolve_read(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.metadata(&abs).await?;
        if !metadata.file_type().is_dir() {
            return Err(RemoteFsError::BadPath(path));
        }
        let mut entries = Vec::new();
        for entry in sftp.read_dir(&abs).await? {
            let name = entry.file_name();
            let abs_child = join_abs(&abs, &name);
            let attrs = entry_attrs(&sftp, &abs_child, entry.metadata()).await;
            let kind = remote_kind(attrs.file_type());
            let has_children =
                kind == RemoteKind::Dir && directory_has_children(&sftp, &abs_child).await;
            entries.push(RemoteEntry {
                path: join_rel(&path, &name),
                name,
                kind,
                size: if kind == RemoteKind::File {
                    attrs.size
                } else {
                    None
                },
                mtime: attrs.modified().ok().and_then(to_secs),
                has_children,
            });
        }
        Ok(entries)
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
        self.write_bytes(relative, bytes, None, false)
            .await
            .map(|_| ())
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
        force: bool,
    ) -> Result<String, RemoteFsError> {
        let bytes = cob_fs::encode_text(text, encoding, eol);
        self.write_bytes(relative, &bytes, expected_etag, force)
            .await
    }

    async fn write_bytes(
        &self,
        relative: &str,
        bytes: &[u8],
        expected_etag: Option<&str>,
        force: bool,
    ) -> Result<String, RemoteFsError> {
        let (rel, target) = self.resolve_parent(relative).await?;
        let parent = target
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_string())
            .ok_or_else(|| RemoteFsError::BadPath(rel.clone()))?;
        let temp = format!("{parent}/{}", self.temp_file_name("tmp"));
        let sftp = self.sftp().await?;
        // A failed stat must never be read as "the file is absent": that is how
        // a stale editor would silently overwrite a remote change.
        let exists = sftp.try_exists(&target).await?;
        let existing = if exists {
            let metadata = sftp.metadata(&target).await?;
            if metadata.file_type().is_dir() {
                return Err(RemoteFsError::IsDirectory(rel));
            }
            Some(metadata)
        } else {
            None
        };
        let current = if force || expected_etag.is_none() {
            None
        } else if let Some(metadata) = existing.as_ref() {
            // Read the target to hash it: `mtime-size` alone misses an edit
            // that lands in the same second and keeps the length. A read
            // failure is reported, never treated as "no conflict".
            let current_etag = if metadata.len() <= ETAG_HASH_LIMIT {
                let current_bytes = sftp.read(&target).await?;
                remote_etag(metadata, Some(&current_bytes))
            } else {
                remote_etag(metadata, None)
            };
            Some((
                current_etag,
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
            WriteDecision::Missing => return Err(RemoteFsError::NotFound(rel)),
            WriteDecision::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                return Err(RemoteFsError::Conflict {
                    current_etag,
                    mtime,
                    size,
                });
            }
        }
        // Replacing a file must not widen its permissions: a 0600 secret
        // would otherwise become the server's default mode. The temp file is
        // chmodded before the rename so the target never has the wrong mode.
        let existing_mode = existing.as_ref().and_then(|metadata| metadata.permissions);
        let result = async {
            let mut file = sftp.create(&temp).await?;
            file.write_all(bytes).await?;
            file.flush().await?;
            drop(file);
            if let Some(mode) = existing_mode
                && let Err(error) = sftp
                    .set_metadata(
                        &temp,
                        FileAttributes {
                            permissions: Some(mode),
                            ..FileAttributes::default()
                        },
                    )
                    .await
            {
                // Some SFTP servers deny SETSTAT. The save still has to
                // succeed, but the widened mode must be visible in the log.
                log::warn!("could not preserve permissions on {target}: {error}");
            }
            replace_remote_file(&sftp, &temp, &target).await
        }
        .await;
        if result.is_err() {
            let _ = sftp.remove_file(&temp).await;
        }
        result?;
        let metadata = sftp.metadata(&target).await?;
        // Must match what `read_file` will produce for the new content,
        // otherwise the next save would conflict with itself.
        Ok(remote_etag(&metadata, Some(bytes)))
    }

    /// Create an empty file. An existing entry is never truncated or replaced:
    /// callers creating a "new file" must see `Exists` instead.
    pub async fn create_file(&self, relative: &str) -> Result<(), RemoteFsError> {
        let (rel, target) = self.resolve_parent(relative).await?;
        let sftp = self.sftp().await?;
        if sftp.try_exists(&target).await? {
            return Err(RemoteFsError::Exists(rel));
        }
        // EXCLUDE fails when the path exists. `try_exists` follows symlinks,
        // so a dangling link reports "missing" and a plain open would create
        // the file at the link's target, outside the workspace.
        let mut file = sftp
            .open_with_flags(
                target,
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            )
            .await?;
        file.flush().await?;
        drop(file);
        Ok(())
    }

    /// Whether `relative` names an entry on the server. A stat failure is
    /// reported, never folded into `false`.
    pub async fn exists(&self, relative: &str) -> Result<bool, RemoteFsError> {
        let (_rel, target) = self.resolve_parent(relative).await?;
        let sftp = self.sftp().await?;
        Ok(sftp.try_exists(&target).await?)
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
        // Mutations resolve the parent only, so a symlink is handled as a link
        // rather than as the entry it points at.
        let (from_rel, source) = self.resolve_parent(from).await?;
        let (to_rel, target) = self.resolve_parent(to).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.symlink_metadata(&source).await?;
        let check = self
            .check_mutation(&MutationRequest {
                kind: MutationKind::Copy,
                from: &from_rel,
                to: &to_rel,
                source_is_dir: metadata.file_type().is_dir(),
                source_is_symlink: metadata.file_type().is_symlink(),
                destination_exists: sftp.try_exists(&target).await?,
                policy: DestinationPolicy::MustNotExist,
            })
            .map_err(|problem| match problem {
                // Links inside a copied directory are skipped; a link as the
                // source itself would copy nothing, so report it instead.
                MutationProblem::SymlinkCopySource => {
                    RemoteFsError::Sftp(format!("cannot copy symlink {from_rel}"))
                }
                other => remote_mutation_error(other, &to_rel),
            })?;
        if check.no_op {
            return Ok(());
        }
        if let Err(error) = self.copy_inner(&sftp, &source, &target, &metadata).await {
            // The destination did not exist before this call, so removing the
            // partially written tree is safe and lets the user retry instead of
            // being blocked by an "already exists" error.
            let _ = remove_remote_tree(&sftp, &target).await;
            return Err(error);
        }
        Ok(())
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
        let mut source_file = sftp.open(source).await?;
        // EXCLUDE refuses an existing entry. `try_exists` above follows
        // symlinks, so a dangling link reports "missing": a plain create would
        // then write through the link, outside the workspace.
        let mut target_file = sftp
            .open_with_flags(
                target,
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            )
            .await?;
        // Stream in bounded chunks: a directory copy must not hold every file
        // (or one large file) in memory.
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = source_file.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            target_file.write_all(&buffer[..read]).await?;
        }
        target_file.flush().await?;
        Ok(())
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), RemoteFsError> {
        let (from_rel, source) = self.resolve_parent(from).await?;
        let (to_rel, target) = self.resolve_parent(to).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.symlink_metadata(&source).await?;
        let check = self
            .check_mutation(&MutationRequest {
                kind: MutationKind::Rename,
                from: &from_rel,
                to: &to_rel,
                source_is_dir: metadata.file_type().is_dir(),
                source_is_symlink: metadata.file_type().is_symlink(),
                destination_exists: sftp.try_exists(&target).await?,
                policy: DestinationPolicy::MustNotExist,
            })
            .map_err(|problem| remote_mutation_error(problem, &to_rel))?;
        if check.no_op {
            return Ok(());
        }
        sftp.rename(source, target).await?;
        Ok(())
    }

    pub async fn delete_file(&self, relative: &str) -> Result<(), RemoteFsError> {
        let (_rel, target) = self.resolve_parent(relative).await?;
        let sftp = self.sftp().await?;
        let metadata = sftp.symlink_metadata(&target).await?;
        if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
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
        // The parent is resolved, never the entry itself: deleting a symlink
        // unlinks the link instead of the directory or file behind it.
        let (rel, target) = self.resolve_parent(relative).await?;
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

impl FsOps for RemoteFs {
    fn case_insensitive_paths(&self) -> bool {
        // A POSIX SFTP server treats `a.txt` and `A.txt` as different files.
        false
    }
}

fn remote_mutation_error(problem: MutationProblem, to_rel: &str) -> RemoteFsError {
    match problem {
        MutationProblem::DestinationExists => RemoteFsError::Exists(to_rel.to_string()),
        MutationProblem::DestinationInsideSource => RemoteFsError::BadPath(to_rel.to_string()),
        MutationProblem::SymlinkCopySource => {
            RemoteFsError::Sftp(format!("cannot copy symlink {to_rel}"))
        }
    }
}

pub fn normalize_rel(path: &str) -> Result<String, RemoteFsError> {
    if path.contains('\0') {
        return Err(RemoteFsError::BadPath(path.to_string()));
    }
    // Remote paths are POSIX: a backslash is a legal file-name byte, not a
    // separator. Rewriting it made such a file unreachable.
    let text = path.to_string();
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
    // A workspace rooted at `/` contains every absolute path. Without this
    // branch `"/etc".strip_prefix("/")` yields `"etc"`, which does not start
    // with `/`, so a root workspace rejected everything.
    if root == "/" {
        return candidate.starts_with('/');
    }
    let root = root.trim_end_matches('/');
    candidate == root
        || candidate
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Move `temp` over `target` without ever leaving the user without a file.
///
/// SFTP `rename` refuses to overwrite, so the old target is moved aside first.
/// If the second rename fails the original is put back before the error is
/// reported; deleting the target up front (the previous behaviour) lost the
/// file whenever the rename failed.
async fn replace_remote_file(
    sftp: &SftpSession,
    temp: &str,
    target: &str,
) -> Result<(), RemoteFsError> {
    if !sftp.try_exists(target).await? {
        return sftp.rename(temp, target).await.map_err(Into::into);
    }
    let backup = format!(
        "{target}.{}-save-backup-{}",
        cob_brand::SLUG,
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    sftp.rename(target, &backup).await?;
    match sftp.rename(temp, target).await {
        Ok(()) => {
            // Best effort: an undeletable backup is harmless.
            let _ = sftp.remove_file(&backup).await;
            Ok(())
        }
        Err(error) => {
            let _ = sftp.rename(&backup, target).await;
            Err(error.into())
        }
    }
}

/// Largest file whose content is folded into the etag. Beyond it the tag falls
/// back to `mtime-size`: reading a multi-gigabyte file on every save to detect
/// a same-second edit is not worth it, and the editor refuses such files anyway.
const ETAG_HASH_LIMIT: u64 = 16 * 1024 * 1024;

/// Fingerprint used as the write precondition.
///
/// A second-resolution mtime plus the size cannot tell two edits apart inside
/// the same second that keep the size, so the content hash is what actually
/// catches a remote change. It matches the local backend's etag scheme.
/// The CPU half of `read_file`, run on the blocking pool so a large file does
/// not stall the SSH runtime's workers (they also service every pane's
/// channel).
struct ReadBody {
    bytes: Vec<u8>,
    text: String,
    encoding: cob_fs::TextEncoding,
    eol: cob_fs::LineEnding,
    binary: bool,
    truncated: bool,
    etag_hash: Option<String>,
}

fn decode_read_body(bytes: Vec<u8>, image: bool, size: u64) -> ReadBody {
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
    let etag_hash = (size <= ETAG_HASH_LIMIT).then(|| sha1_prefix(&bytes));
    ReadBody {
        bytes,
        text,
        encoding,
        eol,
        binary,
        truncated,
        etag_hash,
    }
}

fn remote_etag(metadata: &russh_sftp::protocol::FileAttributes, bytes: Option<&[u8]>) -> String {
    let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
    let size = metadata.len();
    match bytes {
        Some(bytes) if size <= ETAG_HASH_LIMIT => {
            format!("{mtime}-{size}-{}", sha1_prefix(bytes))
        }
        _ => format!("{mtime}-{size}"),
    }
}

/// The first 12 hex digits of the content hash, matching the local
/// `mtime-size-sha1[:12]` scheme.
fn sha1_prefix(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    use sha1::Digest;

    let mut hasher = sha1::Sha1::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hash = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        let _ = write!(hash, "{byte:02x}");
    }
    hash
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
        // A backslash is a legal POSIX file-name character and stays as is.
        assert_eq!(normalize_rel("src\\main.rs").unwrap(), "src\\main.rs");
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
    fn a_root_workspace_contains_every_absolute_path() {
        // A workspace rooted at `/` used to reject all of its own children,
        // which made the whole window unusable.
        assert!(is_inside("/", "/"));
        assert!(is_inside("/", "/etc"));
        assert!(is_inside("/", "/home/dev/src"));
        assert!(!is_inside("/", "etc"));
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

    #[test]
    fn gitignore_rules_match_relative_to_their_directory() {
        let root = parse_ignore_rule("", "*.log\nbuild/\n").expect("root rule");
        assert_eq!(root.decision("debug.log", false), Some(true));
        assert_eq!(root.decision("build", true), Some(true));
        assert_eq!(root.decision("src/main.rs", false), None);

        // A nested file only speaks about paths below its own directory.
        let nested = parse_ignore_rule("src", "secret.txt\n").expect("nested rule");
        assert_eq!(nested.decision("src/secret.txt", false), Some(true));
        assert_eq!(nested.decision("other/secret.txt", false), None);
    }

    #[test]
    fn a_deeper_gitignore_can_whitelist_what_a_parent_ignored() {
        let parent = parse_ignore_rule("", "*.log\n").expect("parent");
        let child = parse_ignore_rule("logs", "!keep.log\n").expect("child");
        // The listing walks deepest first, so the child's whitelist is final.
        let rules = [child, parent];
        assert_eq!(
            rules
                .iter()
                .find_map(|rule| rule.decision("logs/keep.log", false)),
            Some(false)
        );
        assert_eq!(
            rules
                .iter()
                .find_map(|rule| rule.decision("logs/drop.log", false)),
            Some(true)
        );
    }
}
