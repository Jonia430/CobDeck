//! Temp copies of remote images.
//!
//! GPUI's asset loader takes a path, so a remote image is first written to a
//! content-addressed file under the temp directory. That copy is never reused
//! once its tab closes, and nothing removed it, so the directory grew with
//! every remote image ever opened. Stale copies are pruned at startup.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Copies older than this are removed at startup. A live tab always has a
/// fresh copy (it is written when the file is opened), and keeping a day of
/// history leaves another running instance's images alone.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Temp directory holding this app's remote image copies.
pub(crate) fn dir() -> PathBuf {
    std::env::temp_dir().join(format!("{}-remote", cob_brand::SLUG))
}

/// Delete files in `dir` older than `max_age`, returning how many were
/// removed.
///
/// A missing directory and unreadable entries are ignored: this is a cache
/// cleanup and must never turn into a startup failure.
pub(crate) fn prune(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if now.duration_since(modified).unwrap_or_default() >= max_age
            && fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "cob-image-cache-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(dir: &Path, name: &str, modified: SystemTime) {
        let path = dir.join(name);
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(b"png").unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn stale_copies_are_removed_and_fresh_ones_kept() {
        let dir = temp_dir("prune");
        let now = SystemTime::now();
        write_file(
            &dir,
            "stale.png",
            now - Duration::from_secs(3 * 24 * 60 * 60),
        );
        write_file(&dir, "fresh.png", now);

        assert_eq!(prune(&dir, MAX_AGE), 1);
        assert!(!dir.join("stale.png").exists());
        assert!(dir.join("fresh.png").exists());
    }

    #[test]
    fn a_missing_directory_is_not_an_error() {
        let dir = temp_dir("missing").join("nested");
        assert_eq!(prune(&dir, MAX_AGE), 0);
    }
}
