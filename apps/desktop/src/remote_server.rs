//! Choose and connect the remote workspace backend for a window.
//!
//! A remote window prefers `cobdeck-server` when this executable ships a build
//! for the detected remote target. The server asset lives beside the
//! executable under `server/<rust-target>/cobdeck-server` (overridable with
//! `COBDECK_SERVER_ASSETS_DIR`). When the platform probe fails or no asset is
//! bundled for that target, the connection falls back to the existing SFTP
//! backend. Once a server asset is selected, bootstrap or handshake failures
//! are returned instead of silently falling back.

use std::fmt;
use std::path::{Path, PathBuf};

use cob_server_bootstrap::{BootstrapError, ServerTarget, SshServerTransport, probe_target};
use cob_ssh::SshControl;

use crate::backend::Backend;

/// Environment variable that overrides the directory holding per-target server
/// assets. Intended for development and packaging tests.
pub(crate) const SERVER_ASSETS_DIR_ENV: &str = "COBDECK_SERVER_ASSETS_DIR";

/// File name of a server asset inside its target directory.
fn server_asset_file() -> String {
    format!("{}-server", cob_brand::SLUG)
}

/// Failure to resolve or load a bundled server asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServerAssetError {
    /// The executable location could not be inspected to find the default root.
    RootUnavailable(String),
    /// No asset exists for the target; the path is the one that was checked.
    Missing(PathBuf),
    /// The asset exists but contains no bytes.
    Empty(PathBuf),
    /// The asset could not be read; carries the path and the OS error.
    Unreadable { path: PathBuf, message: String },
}

impl fmt::Display for ServerAssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootUnavailable(message) => {
                write!(f, "cannot locate the server assets directory: {message}")
            }
            Self::Missing(path) => write!(f, "server asset missing: {}", path.display()),
            Self::Empty(path) => write!(f, "server asset is empty: {}", path.display()),
            Self::Unreadable { path, message } => {
                write!(f, "server asset unreadable: {}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for ServerAssetError {}

/// Pick the asset root from an optional environment override and the directory
/// containing the executable. An empty override is ignored.
pub(crate) fn resolve_assets_root(env_override: Option<PathBuf>, exe_dir: &Path) -> PathBuf {
    match env_override {
        Some(path) if !path.as_os_str().is_empty() => path,
        _ => exe_dir.join("server"),
    }
}

/// Directory holding the per-target server assets for this process.
pub(crate) fn server_assets_root() -> Result<PathBuf, ServerAssetError> {
    let env_override = std::env::var_os(SERVER_ASSETS_DIR_ENV).map(PathBuf::from);
    if let Some(path) = env_override
        .as_ref()
        .filter(|path| !path.as_os_str().is_empty())
    {
        return Ok(path.clone());
    }
    let exe = std::env::current_exe()
        .map_err(|error| ServerAssetError::RootUnavailable(error.to_string()))?;
    let exe_dir = exe
        .parent()
        .ok_or_else(|| ServerAssetError::RootUnavailable(exe.display().to_string()))?;
    Ok(resolve_assets_root(env_override, exe_dir))
}

/// Path of the server asset for `target` under `root`.
pub(crate) fn server_asset_path(root: &Path, target: ServerTarget) -> PathBuf {
    root.join(target.rust_target()).join(server_asset_file())
}

/// Read the server asset for `target` from an explicit asset root.
pub(crate) fn read_server_asset_from(
    root: &Path,
    target: ServerTarget,
) -> Result<Vec<u8>, ServerAssetError> {
    let path = server_asset_path(root, target);
    match std::fs::read(&path) {
        Ok(bytes) if bytes.is_empty() => Err(ServerAssetError::Empty(path)),
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(ServerAssetError::Missing(path))
        }
        Err(error) => Err(ServerAssetError::Unreadable {
            path,
            message: error.to_string(),
        }),
    }
}

/// Read the server asset for `target` from the process asset root.
pub(crate) fn load_server_asset(target: ServerTarget) -> Result<Vec<u8>, ServerAssetError> {
    let root = server_assets_root()?;
    read_server_asset_from(&root, target)
}

/// Backend chosen for a remote workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackendPlan {
    /// Use `cobdeck-server` with the asset selected for the remote target.
    Server {
        target: ServerTarget,
        binary: Vec<u8>,
    },
    /// Keep the existing SFTP backend; `reason` is logged.
    Sftp { reason: String },
}

/// Decide between the server backend and SFTP from the platform probe result
/// and an asset loader. A failed probe or missing/invalid asset falls back to
/// SFTP; a selected asset always stays on the server path.
pub(crate) fn select_backend(
    probe: Result<ServerTarget, BootstrapError>,
    load_asset: impl FnOnce(ServerTarget) -> Result<Vec<u8>, ServerAssetError>,
) -> BackendPlan {
    let target = match probe {
        Ok(target) => target,
        Err(error) => {
            return BackendPlan::Sftp {
                reason: format!("remote target probe failed: {error}"),
            };
        }
    };
    match load_asset(target) {
        Ok(binary) => BackendPlan::Server { target, binary },
        Err(error) => BackendPlan::Sftp {
            reason: format!("server asset unavailable: {error}"),
        },
    }
}

/// Connect a remote workspace, preferring `cobdeck-server` when a matching
/// asset is bundled and falling back to SFTP otherwise.
pub(crate) async fn connect_backend(
    control: SshControl,
    root: String,
    home: String,
) -> anyhow::Result<Backend> {
    let probe = {
        let transport = SshServerTransport::new(&control);
        probe_target(&transport).await
    };
    match select_backend(probe, load_server_asset) {
        BackendPlan::Sftp { reason } => {
            log::warn!("remote backend: falling back to SFTP: {reason}");
            Backend::connect_remote(control, root).await
        }
        BackendPlan::Server { target, binary } => {
            log::info!(
                "remote backend: using {} server asset for {} ({} bytes)",
                cob_brand::SLUG,
                target.rust_target(),
                binary.len()
            );
            Backend::connect_server(
                control,
                root,
                home,
                cob_brand::VERSION.to_string(),
                &binary,
                Some(target),
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_asset(root: &Path, target: ServerTarget, bytes: &[u8]) {
        let path = server_asset_path(root, target);
        std::fs::create_dir_all(path.parent().expect("asset parent")).expect("asset directory");
        std::fs::write(path, bytes).expect("asset file");
    }

    #[test]
    fn asset_root_prefers_a_non_empty_override() {
        let exe_dir = Path::new("C:\\Program Files\\CobDeck");
        assert_eq!(
            resolve_assets_root(Some(PathBuf::from("D:\\assets")), exe_dir),
            PathBuf::from("D:\\assets")
        );
        assert_eq!(
            resolve_assets_root(Some(PathBuf::new()), exe_dir),
            exe_dir.join("server")
        );
        assert_eq!(resolve_assets_root(None, exe_dir), exe_dir.join("server"));
    }

    #[test]
    fn reads_the_asset_for_the_requested_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_asset(dir.path(), ServerTarget::LinuxX86_64, b"server-binary");

        let bytes = read_server_asset_from(dir.path(), ServerTarget::LinuxX86_64)
            .expect("the existing asset should load");

        assert_eq!(bytes, b"server-binary");
        assert_eq!(
            server_asset_path(dir.path(), ServerTarget::LinuxX86_64),
            dir.path()
                .join("x86_64-unknown-linux-musl")
                .join("cobdeck-server")
        );
    }

    #[test]
    fn targets_are_isolated_by_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_asset(dir.path(), ServerTarget::LinuxX86_64, b"linux-x64");
        write_asset(dir.path(), ServerTarget::MacosAarch64, b"macos-arm64");

        assert_eq!(
            read_server_asset_from(dir.path(), ServerTarget::LinuxX86_64).expect("linux asset"),
            b"linux-x64"
        );
        assert_eq!(
            read_server_asset_from(dir.path(), ServerTarget::MacosAarch64).expect("macos asset"),
            b"macos-arm64"
        );
        let error = read_server_asset_from(dir.path(), ServerTarget::LinuxAarch64)
            .expect_err("an absent target must not borrow another target's asset");
        assert!(error.to_string().contains("aarch64-unknown-linux-musl"));
    }

    #[test]
    fn missing_asset_reports_the_checked_path() {
        let dir = tempfile::tempdir().expect("tempdir");

        let error = read_server_asset_from(dir.path(), ServerTarget::LinuxX86_64)
            .expect_err("a missing asset must be an error");

        let expected = server_asset_path(dir.path(), ServerTarget::LinuxX86_64);
        match &error {
            ServerAssetError::Missing(path) => assert_eq!(path, &expected),
            other => panic!("expected Missing, got {other:?}"),
        }
        assert!(error.to_string().contains(&expected.display().to_string()));
    }

    #[test]
    fn empty_asset_reports_the_checked_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_asset(dir.path(), ServerTarget::LinuxX86_64, b"");

        let error = read_server_asset_from(dir.path(), ServerTarget::LinuxX86_64)
            .expect_err("an empty asset must be an error");

        let expected = server_asset_path(dir.path(), ServerTarget::LinuxX86_64);
        match &error {
            ServerAssetError::Empty(path) => assert_eq!(path, &expected),
            other => panic!("expected Empty, got {other:?}"),
        }
        assert!(error.to_string().contains(&expected.display().to_string()));
    }

    #[test]
    fn unreadable_asset_reports_the_checked_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = server_asset_path(dir.path(), ServerTarget::LinuxX86_64);
        std::fs::create_dir_all(&path).expect("directory at the asset path");

        let error = read_server_asset_from(dir.path(), ServerTarget::LinuxX86_64)
            .expect_err("a directory at the asset path is not readable bytes");

        match &error {
            ServerAssetError::Unreadable { path: reported, .. } => assert_eq!(reported, &path),
            other => panic!("expected Unreadable, got {other:?}"),
        }
        assert!(error.to_string().contains(&path.display().to_string()));
    }

    #[test]
    fn a_failed_probe_falls_back_to_sftp() {
        let plan = select_backend(
            Err(BootstrapError::Remote("connection closed".to_string())),
            |_| panic!("asset lookup must not run when the probe failed"),
        );

        match plan {
            BackendPlan::Sftp { reason } => {
                assert!(reason.contains("connection closed"), "reason: {reason}");
            }
            other => panic!("expected Sftp fallback, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_asset_falls_back_to_sftp() {
        let plan = select_backend(Ok(ServerTarget::LinuxX86_64), |target| {
            Err(ServerAssetError::Missing(server_asset_path(
                Path::new("/assets"),
                target,
            )))
        });

        match plan {
            BackendPlan::Sftp { reason } => {
                assert!(
                    reason.contains("x86_64-unknown-linux-musl"),
                    "reason: {reason}"
                );
            }
            other => panic!("expected Sftp fallback, got {other:?}"),
        }
    }

    #[test]
    fn a_bundled_asset_selects_the_server_backend() {
        let plan = select_backend(Ok(ServerTarget::LinuxAarch64), |target| {
            assert_eq!(target, ServerTarget::LinuxAarch64);
            Ok(b"server-bytes".to_vec())
        });

        assert_eq!(
            plan,
            BackendPlan::Server {
                target: ServerTarget::LinuxAarch64,
                binary: b"server-bytes".to_vec(),
            }
        );
    }
}
