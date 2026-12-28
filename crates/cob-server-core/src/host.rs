//! Host-level RPC behavior: login home, host directory browsing and local
//! agent discovery.
//!
//! Directory browsing mirrors `cob-remote`'s remote picker contract: paths
//! must be absolute and free of NUL bytes, are canonicalized and must name an
//! existing directory, and listings return only direct subdirectories (never
//! following symlinks), sorted case-insensitively by name with an exact-name
//! tie-break and capped at [`MAX_HOST_DIRS`] entries.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cob_agent::{AgentHealth, AgentView, DiscoveryOptions, discover_local, resolve_registry};
use cob_server_protocol::{
    AgentDiscoveryEntry, AgentDiscoveryResult, AgentHealthDto, ErrorCode, HostDirEntry,
    HostInfoResult, HostListDirsResult,
};

use crate::error::CoreError;

/// Maximum number of directories returned by one `host.list_dirs` call.
pub const MAX_HOST_DIRS: usize = 2000;

/// Resolve the server login directory used by `host.info`.
///
/// An explicit override wins; otherwise `HOME` is preferred, then the current
/// working directory. The server resolves the platform home directory and
/// passes it through [`crate::Core::with_home_dir`]. Resolution never panics:
/// if every source fails the result is empty.
pub fn host_home(override_home: Option<&Path>) -> String {
    if let Some(home) = override_home {
        return home.display().to_string();
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).display().to_string();
    }
    std::env::current_dir()
        .map(|dir| dir.display().to_string())
        .unwrap_or_default()
}

/// Result of `host.info` with an optional configured home directory.
pub fn host_info(override_home: Option<&Path>) -> HostInfoResult {
    HostInfoResult {
        home: host_home(override_home),
    }
}

/// Resolve `path` to its canonical spelling and verify it is a directory.
pub fn canonical_dir(path: &str) -> Result<String, CoreError> {
    if path.contains('\0') {
        return Err(CoreError::invalid_params(format!(
            "host path contains NUL: {path:?}"
        )));
    }
    let candidate = Path::new(path);
    if !candidate.is_absolute() {
        return Err(CoreError::invalid_params(format!(
            "host path must be absolute: {path}"
        )));
    }
    let canonical = fs::canonicalize(candidate).map_err(|error| map_io_error(path, error))?;
    let canonical_display = canonical.display().to_string();
    let metadata =
        fs::metadata(&canonical).map_err(|error| map_io_error(&canonical_display, error))?;
    if !metadata.is_dir() {
        return Err(CoreError::new(
            ErrorCode::NotADirectory,
            format!("not a directory: {canonical_display}"),
        ));
    }
    Ok(canonical_display)
}

/// List the direct subdirectories of an existing host directory.
pub fn list_dirs(path: &str) -> Result<HostListDirsResult, CoreError> {
    let canonical = canonical_dir(path)?;
    let canonical_path = Path::new(&canonical);
    let entries = fs::read_dir(canonical_path).map_err(|error| map_io_error(&canonical, error))?;
    let mut dirs = Vec::new();
    for entry in entries {
        if dirs.len() >= MAX_HOST_DIRS {
            break;
        }
        let entry = entry.map_err(|error| map_io_error(&canonical, error))?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        // `DirEntry::file_type` does not follow symlinks, so links to
        // directories stay out of the picker.
        let file_type = entry
            .file_type()
            .map_err(|error| map_io_error(&entry.path().display().to_string(), error))?;
        if !file_type.is_dir() {
            continue;
        }
        dirs.push(HostDirEntry {
            name,
            path: canonical_path.join(&file_name).display().to_string(),
        });
    }
    dirs.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(HostListDirsResult {
        path: canonical,
        dirs,
    })
}

/// Discover the built-in agents installed on the server host, preserving
/// registry order.
pub fn discover_agents(params: cob_server_protocol::AgentDiscoveryParams) -> AgentDiscoveryResult {
    let views = if params.for_chat {
        cob_agent::chat::discover_launchers()
    } else {
        discover_local(&resolve_registry(&[], &[]), DiscoveryOptions::default())
    };
    AgentDiscoveryResult {
        agents: views.into_iter().map(discovery_entry).collect(),
    }
}

fn discovery_entry(view: AgentView) -> AgentDiscoveryEntry {
    let id = view.id().to_string();
    let path = view.path.map(|path| path.display().to_string());
    let health = match view.health {
        AgentHealth::Ok => AgentHealthDto::Ok,
        AgentHealth::Missing => AgentHealthDto::Missing,
        AgentHealth::ProbeFailed => AgentHealthDto::ProbeFailed,
    };
    AgentDiscoveryEntry {
        id,
        installed: view.installed,
        path,
        version: view.version,
        health,
    }
}

fn map_io_error(path: &str, error: io::Error) -> CoreError {
    match error.kind() {
        io::ErrorKind::NotFound => {
            CoreError::new(ErrorCode::NotFound, format!("not found: {path}"))
        }
        io::ErrorKind::NotADirectory => {
            CoreError::new(ErrorCode::NotADirectory, format!("not a directory: {path}"))
        }
        io::ErrorKind::PermissionDenied => CoreError::new(
            ErrorCode::PermissionDenied,
            format!("permission denied: {path}: {error}"),
        ),
        _ => CoreError::new(
            ErrorCode::Internal,
            format!("host path error {path}: {error}"),
        ),
    }
}
