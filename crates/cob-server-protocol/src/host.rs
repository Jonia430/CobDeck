//! Host-level filesystem wire contract for remote workspace browsing.
//!
//! The desktop uses these RPCs to resolve and browse directories on the server
//! host without opening a workspace first:
//!
//! - `host.info` takes no parameters and returns [`HostInfoResult`] with the
//!   server login directory (`home`). The server resolves it from the `HOME`
//!   environment variable first, then the platform home directory, then the
//!   process working directory.
//! - `host.list_dirs` takes [`HostPathParams`] and returns
//!   [`HostListDirsResult`] with the canonical path and its direct
//!   subdirectories. Entries are sorted case-insensitively by name with an
//!   exact-name tie-break and capped at 2000 entries.
//! - `host.canonical_dir` takes [`HostPathParams`] and returns
//!   [`HostDirResult`] with the canonical spelling of an existing directory.
//!
//! The two path RPCs require absolute paths without NUL bytes. A relative or
//! malformed path is `invalid_params`; a missing path is `not_found`; a path
//! that exists but is not a directory is `not_a_directory`; an access denial is
//! `permission_denied`; any other failure is `internal`. Entry paths are joined
//! with the host platform separator.

use serde::{Deserialize, Serialize};

/// Capability advertised by servers that host the `host.*` filesystem RPCs.
pub const CAPABILITY_HOST: &str = "host";

/// `host.info` takes no parameters and returns [`HostInfoResult`].
pub const METHOD_HOST_INFO: &str = "host.info";
/// `host.list_dirs` takes [`HostPathParams`] and returns [`HostListDirsResult`].
pub const METHOD_HOST_LIST_DIRS: &str = "host.list_dirs";
/// `host.canonical_dir` takes [`HostPathParams`] and returns [`HostDirResult`].
pub const METHOD_HOST_CANONICAL_DIR: &str = "host.canonical_dir";

/// Result of `host.info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfoResult {
    /// Server login directory, spelled for the server host platform.
    pub home: String,
}

/// Parameters of `host.list_dirs` and `host.canonical_dir`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPathParams {
    /// Absolute path on the server host.
    pub path: String,
}

/// One direct subdirectory of a host directory listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDirEntry {
    /// Directory name without any parent path.
    pub name: String,
    /// Full path joined to the canonical listing directory using the host
    /// platform separator.
    pub path: String,
}

/// Result of `host.list_dirs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostListDirsResult {
    /// Canonical spelling of the requested directory.
    pub path: String,
    /// Direct subdirectories, sorted by name and capped at 2000 entries.
    pub dirs: Vec<HostDirEntry>,
}

/// Result of `host.canonical_dir`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDirResult {
    /// Canonical spelling of the requested directory.
    pub path: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_constants_match_the_wire_names() {
        assert_eq!(CAPABILITY_HOST, "host");
        assert_eq!(METHOD_HOST_INFO, "host.info");
        assert_eq!(METHOD_HOST_LIST_DIRS, "host.list_dirs");
        assert_eq!(METHOD_HOST_CANONICAL_DIR, "host.canonical_dir");
    }

    #[test]
    fn host_dtos_round_trip() {
        let info = HostInfoResult {
            home: "/home/dev".into(),
        };
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value, serde_json::json!({ "home": "/home/dev" }));
        assert_eq!(
            serde_json::from_value::<HostInfoResult>(value).unwrap(),
            info
        );

        let params = HostPathParams {
            path: "/srv/app".into(),
        };
        let value = serde_json::to_value(&params).unwrap();
        assert_eq!(value, serde_json::json!({ "path": "/srv/app" }));
        assert_eq!(
            serde_json::from_value::<HostPathParams>(value).unwrap(),
            params
        );
        assert!(serde_json::from_value::<HostPathParams>(serde_json::json!({})).is_err());

        let listing = HostListDirsResult {
            path: "/srv/app".into(),
            dirs: vec![
                HostDirEntry {
                    name: "src".into(),
                    path: "/srv/app/src".into(),
                },
                HostDirEntry {
                    name: "tests".into(),
                    path: "/srv/app/tests".into(),
                },
            ],
        };
        let value = serde_json::to_value(&listing).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "path": "/srv/app",
                "dirs": [
                    { "name": "src", "path": "/srv/app/src" },
                    { "name": "tests", "path": "/srv/app/tests" }
                ]
            })
        );
        assert_eq!(
            serde_json::from_value::<HostListDirsResult>(value).unwrap(),
            listing
        );

        let dir = HostDirResult {
            path: "/srv/app".into(),
        };
        let value = serde_json::to_value(&dir).unwrap();
        assert_eq!(value, serde_json::json!({ "path": "/srv/app" }));
        assert_eq!(serde_json::from_value::<HostDirResult>(value).unwrap(), dir);
    }
}
