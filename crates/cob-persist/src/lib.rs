//! Atomic writes for the small JSON stores.
//!
//! Every store (settings, layouts, workspace state, recents, saved sessions,
//! hot-exit backups) writes through a per-write temp file in the target
//! directory and renames it over the target:
//!
//! - a fixed temp name collides when two windows save at the same time, so one
//!   write could rename the other's half-written content into place;
//! - deleting the target before renaming leaves the store missing if the
//!   process dies in between.
//!
//! The temp file is flushed before the rename, so a power loss cannot leave a
//! renamed-but-empty file behind.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Write `bytes` to `path` atomically.
///
/// A failed write or rename removes the temp file and leaves the previous
/// contents untouched. Missing parent directories are created.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Preserve a file a store has already read and determined it cannot use.
/// The caller owns validation, recovery policy and any subsequent merge.
///
/// Include the process and a per-call id because multiple windows can recover
/// different contents at the same path within a single second. Skip names
/// left by an earlier process even if its process id has been reused.
pub fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    loop {
        let mut filename = name.to_os_string();
        filename.push(format!(
            ".broken-{stamp}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let backup = path.with_file_name(filename);
        match fs::symlink_metadata(&backup) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::rename(path, &backup)?;
        return Ok(backup);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cob-persist-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn repeated_recovery_keeps_each_original_file() {
        let dir = temp_dir("recover");
        let path = dir.join("workspaces.json");
        fs::write(&path, [0xff, 0x00]).unwrap();
        let first = move_aside(&path).unwrap();
        fs::write(&path, b"unreadable").unwrap();
        let second = move_aside(&path).unwrap();
        assert_ne!(first, second);
        assert!(!path.exists());
        assert_eq!(fs::read(first).unwrap(), [0xff, 0x00]);
        assert_eq!(fs::read(second).unwrap(), b"unreadable");
        assert!(move_aside(&dir).is_err());
        assert!(dir.is_dir());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replaces_the_target_and_leaves_no_temp_file() {
        let dir = temp_dir("replace");
        let path = dir.join("state.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn creates_missing_parent_directories() {
        let dir = temp_dir("parents");
        let path = dir.join("nested").join("settings.json");
        write_atomic(&path, b"{}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
