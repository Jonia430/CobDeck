//! On-disk layout and single-instance lock under `~/.cobdeck` (or an explicit
//! state root for tests and portable setups).
//!
//! Versioned server binaries live directly in the root; mutable runtime state
//! lives in `state/`, `logs/` and `run/` so an upgrade only adds a new binary
//! beside the old one.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cob_brand::{HIDDEN_DIR, SLUG, VERSION};
use cob_server_protocol::PROTOCOL_VERSION;

/// Environment override for the server state root. Used by tests and by
/// portable or sandboxed setups; the desktop never sets it implicitly.
pub const STATE_ROOT_ENV: &str = "COBDECK_SERVER_STATE_DIR";

/// File name of the single-instance lock relative to the state root.
pub const LOCK_FILE: &str = "server.lock";

/// The `~/.cobdeck` layout owned by the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateLayout {
    root: PathBuf,
}

impl StateLayout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Resolve the state root: `COBDECK_SERVER_STATE_DIR`, otherwise
    /// `<home>/.cobdeck`.
    pub fn for_current_user() -> io::Result<Self> {
        if let Some(explicit) = std::env::var_os(STATE_ROOT_ENV)
            && !explicit.is_empty()
        {
            return Ok(Self::new(PathBuf::from(explicit)));
        }
        let home = dirs::home_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory is unknown"))?;
        Ok(Self::new(home.join(HIDDEN_DIR)))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Versioned server executable path: `~/.cobdeck/cobdeck-server-vX.Y.Z`.
    pub fn server_binary_path(&self, version: &str) -> PathBuf {
        self.root.join(server_binary_name(version))
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    pub fn workspaces_dir(&self) -> PathBuf {
        self.state_dir().join("workspaces")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.state_dir().join("sessions")
    }

    pub fn agents_dir(&self) -> PathBuf {
        self.state_dir().join("agents")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.state_dir().join(LOCK_FILE)
    }

    /// Create the directory layout with user-private permissions (0700 on
    /// Unix). Safe to call repeatedly and concurrently.
    pub fn ensure(&self) -> io::Result<()> {
        for dir in [
            self.root.clone(),
            self.state_dir(),
            self.workspaces_dir(),
            self.sessions_dir(),
            self.agents_dir(),
            self.logs_dir(),
            self.run_dir(),
        ] {
            create_private_dir(&dir)?;
        }
        Ok(())
    }
}

/// File name of a versioned server binary, e.g. `cobdeck-server-v0.2.4`.
pub fn server_binary_name(version: &str) -> String {
    format!("{SLUG}-server-v{version}")
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    if path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Tighten directories created by an older build or by hand; ignore
            // failures on filesystems without POSIX modes.
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        }
        return Ok(());
    }
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Exclusive ownership of a state root for the lifetime of one server process.
///
/// The lock is held by an open file handle with an OS-level exclusive lock
/// (`flock` on Unix, no shared write access on Windows), so it is released
/// automatically when the process exits or crashes. The file records the
/// owning pid, server version, protocol version and start time for diagnostics.
#[derive(Debug)]
pub struct ServerLock {
    path: PathBuf,
    file: Option<fs::File>,
}

#[derive(Debug)]
pub enum LockError {
    AlreadyRunning { pid: Option<u32> },
    Io(io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning { pid: Some(pid) } => {
                write!(f, "another server is already running (pid {pid})")
            }
            Self::AlreadyRunning { pid: None } => {
                write!(f, "another server is already running")
            }
            Self::Io(error) => write!(f, "server lock error: {error}"),
        }
    }
}

impl std::error::Error for LockError {}

impl From<io::Error> for LockError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl ServerLock {
    /// Acquire the single-instance lock inside `layout`'s state directory.
    pub fn acquire(layout: &StateLayout) -> Result<Self, LockError> {
        layout.ensure()?;
        let path = layout.lock_path();
        let (file, mut locked) = open_locked(&path)?;
        let pid = std::process::id();
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        locked.set_len(0)?;
        writeln!(locked, "pid={pid}")?;
        writeln!(locked, "version={VERSION}")?;
        writeln!(locked, "protocol={PROTOCOL_VERSION}")?;
        writeln!(locked, "started={started}")?;
        locked.flush()?;
        Ok(Self {
            path,
            file: Some(file),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Open and exclusively lock `path`. Returns the owning handle and a writable
/// handle for metadata (the same file on Unix; a second handle is avoided on
/// Windows where share modes are per-open).
fn open_locked(path: &Path) -> Result<(fs::File, fs::File), LockError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::io::AsRawFd;

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        // SAFETY: `file` is a live descriptor; flock only manipulates the
        // advisory lock associated with this open file description.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::WouldBlock {
                return Err(LockError::AlreadyRunning {
                    pid: read_lock_owner(path),
                });
            }
            return Err(LockError::Io(error));
        }
        let writer = file.try_clone()?;
        Ok((file, writer))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        // Grant read access to diagnostics while denying concurrent writers:
        // a second ServerLock open requests write access and fails sharing.
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ)
            .open(path);
        let file = match file {
            Ok(file) => file,
            Err(error)
                if error.raw_os_error() == Some(32)
                    || error.kind() == io::ErrorKind::PermissionDenied =>
            {
                return Err(LockError::AlreadyRunning {
                    pid: read_lock_owner(path),
                });
            }
            Err(error) => return Err(LockError::Io(error)),
        };
        let writer = file.try_clone()?;
        Ok((file, writer))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    LockError::AlreadyRunning {
                        pid: read_lock_owner(path),
                    }
                } else {
                    LockError::Io(error)
                }
            })?;
        let writer = file.try_clone()?;
        Ok((file, writer))
    }
}

impl Drop for ServerLock {
    fn drop(&mut self) {
        // Close the lock handle first so the path can be removed on Windows too.
        self.file.take();
        let _ = fs::remove_file(&self.path);
    }
}

fn read_lock_owner(path: &Path) -> Option<u32> {
    let text = fs::read_to_string(path).ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix("pid=")
            .and_then(|value| value.trim().parse::<u32>().ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_name_and_paths_are_versioned_and_private() {
        let layout = StateLayout::new("/tmp/example/.cobdeck");
        assert_eq!(server_binary_name("1.2.0"), "cobdeck-server-v1.2.0");
        assert_eq!(
            layout.server_binary_path("1.2.0"),
            Path::new("/tmp/example/.cobdeck/cobdeck-server-v1.2.0")
        );
        assert_eq!(
            layout.lock_path(),
            Path::new("/tmp/example/.cobdeck/state/server.lock")
        );
    }

    #[test]
    fn ensure_creates_expected_layout() {
        let dir = tempfile::tempdir().unwrap();
        let layout = StateLayout::new(dir.path().join(".cobdeck"));
        layout.ensure().unwrap();
        for path in [
            layout.root().to_path_buf(),
            layout.state_dir(),
            layout.workspaces_dir(),
            layout.sessions_dir(),
            layout.agents_dir(),
            layout.logs_dir(),
            layout.run_dir(),
        ] {
            assert!(path.is_dir(), "missing {}", path.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(layout.root()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
    }

    #[test]
    fn second_lock_is_rejected_and_drop_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let layout = StateLayout::new(dir.path().join(".cobdeck"));
        let lock = ServerLock::acquire(&layout).unwrap();
        let error = ServerLock::acquire(&layout).unwrap_err();
        assert!(matches!(error, LockError::AlreadyRunning { .. }));
        assert!(layout.lock_path().exists());
        drop(lock);
        assert!(!layout.lock_path().exists());
        let _again = ServerLock::acquire(&layout).unwrap();
    }

    #[test]
    fn stale_lock_from_dead_process_is_reclaimed() {
        let dir = tempfile::tempdir().unwrap();
        let layout = StateLayout::new(dir.path().join(".cobdeck"));
        layout.ensure().unwrap();
        // Pid 0 is never a live owner.
        fs::write(layout.lock_path(), "pid=0\nversion=0.0.1\n").unwrap();
        let lock = ServerLock::acquire(&layout).unwrap();
        let text = fs::read_to_string(lock.path()).unwrap();
        assert!(text.contains(&format!("pid={}", std::process::id())));
    }
}
