//! Content-addressed temp files for remote image previews.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub(crate) const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) fn dir() -> PathBuf {
    std::env::temp_dir().join(format!("{}-v1-remote-images", cob_brand::SLUG))
}

pub(crate) fn write_remote(
    path: &str,
    etag: &str,
    bytes: &[u8],
) -> Result<PathBuf, std::io::Error> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    etag.hash(&mut hasher);
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| extension.chars().all(|ch| ch.is_ascii_alphanumeric()))
        .unwrap_or("img");
    let dir = dir();
    std::fs::create_dir_all(&dir)?;
    let cached = dir.join(format!("{:016x}.{extension}", hasher.finish()));
    if std::fs::metadata(&cached).is_ok_and(|metadata| metadata.len() == bytes.len() as u64) {
        return Ok(cached);
    }
    cob_persist::write_atomic(&cached, bytes)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(cached)
}

pub(crate) fn prune(dir: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if metadata.is_file() && now.duration_since(modified).unwrap_or_default() >= max_age {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_names_are_stable_and_include_a_safe_extension() {
        let first = write_remote("assets/logo.png", "1-2", b"png").unwrap();
        let second = write_remote("assets/logo.png", "1-2", b"png").unwrap();

        assert_eq!(first, second);
        assert_eq!(
            first.extension().and_then(|value| value.to_str()),
            Some("png")
        );
        assert_eq!(std::fs::read(first).unwrap(), b"png");
    }
}
