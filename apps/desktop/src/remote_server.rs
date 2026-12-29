//! Load the required Server binary for the detected remote platform.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cob_server_bootstrap::{ServerTarget, SshServerTransport, ensure_compatible_server};
use cob_server_client::{Client, ClientIdentity};
use cob_ssh::SshControl;

use crate::i18n::tr;
use crate::server_backend::ServerFs;

mod runtime;
#[cfg(test)]
pub(crate) use runtime::repair_with;
pub(crate) use runtime::{HardUpdate, UpdateResult, hard_update, repair_remote};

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

pub(crate) async fn reinstall_server(control: &SshControl, home: &str) -> anyhow::Result<cob_server_bootstrap::ServerInstall> {
    cob_server_bootstrap::reinstall_server(
        &SshServerTransport::new(control),
        home,
        cob_brand::VERSION,
        |target| load_server_asset(target).map_err(anyhow::Error::from),
    )
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpgradeState {
    Current,
    Newer,
    Unknown,
    Legacy,
    Pending,
}

pub(crate) fn upgrade_state(running: &str, capabilities: &[String]) -> UpgradeState {
    let target = cob_brand::VERSION;
    if running == target {
        return UpgradeState::Current;
    }
    match crate::updates::version_is_newer(target, running) {
        Ok(false) => UpgradeState::Newer,
        Err(_) => UpgradeState::Unknown,
        Ok(true)
            if capabilities
                .iter()
                .any(|c| c == cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE) =>
        {
            UpgradeState::Pending
        }
        Ok(true) => UpgradeState::Legacy,
    }
}

pub(crate) async fn deployed_version(control: &SshControl, home: &str) -> anyhow::Result<String> {
    use cob_server_bootstrap::{probe_target, remote_binary_path, verify_server};
    let transport = SshServerTransport::new(control);
    let target = probe_target(&transport).await?;
    let path = remote_binary_path(home, cob_brand::VERSION)?;
    Ok(verify_server(&transport, &path, cob_brand::VERSION, target)
        .await?
        .server_version)
}

async fn request_upgrade(client: &Client) -> anyhow::Result<bool> {
    let welcome = client.welcome();
    if upgrade_state(&welcome.server_version, &welcome.capabilities) != UpgradeState::Pending {
        return Ok(false);
    }
    Ok(client
        .request_typed(cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE, &())
        .await?)
}

async fn reconnect_after_upgrade(
    control: &SshControl,
    home: &str,
    install: &cob_server_bootstrap::ServerInstall,
) -> anyhow::Result<Arc<Client>> {
    // The previous daemon must release its lock before --attach can start the successor.
    let mut last_error = None;
    for delay in [100, 300, 600] {
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        match ServerFs::handshake_client(control, home, install, ClientIdentity::default()).await {
            Ok(client) => {
                let health = client.health().await?;
                anyhow::ensure!(
                    health.server_version == client.welcome().server_version,
                    "Server health and handshake versions differ"
                );
                return Ok(client);
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap().into())
}

// Older daemons cannot hand off their socket. Keep their lock, PTYs and
// session store untouched. Once created, reuse this root across reconnects
// and subsequent cooperative upgrades even after the old daemon disappears.
fn isolated_root(root: &str) -> String {
    format!("{root}/runtime-v2")
}

async fn prepare_install(
    control: &SshControl,
    home: &str,
) -> anyhow::Result<cob_server_bootstrap::ServerInstall> {
    use cob_server_bootstrap::{ServerTransport, shell_quote};
    let transport = SshServerTransport::new(control);
    let mut install = ensure_compatible_server(&transport, home, cob_brand::VERSION, |target| {
        load_server_asset(target).map_err(anyhow::Error::from)
    })
    .await?;
    // A developer build can introduce the split ABI without changing semver.
    // A running legacy daemon and its session store stay in their original root.
    if !runtime::supports_split(&install) && !install.uploaded
        && let Ok(bytes) = load_server_asset(install.target)
    {
        install = cob_server_bootstrap::ensure_server(
            &transport, home, cob_brand::VERSION, &bytes, Some(install.target),
        ).await?;
    }
    if runtime::supports_split(&install) {
        return Ok(install);
    }
    let root = isolated_root(&install.state_root);
    let check = format!("if [ -d {} ]; then echo isolated; fi", shell_quote(&root));
    let output = ServerTransport::exec(&transport, &check).await?;
    anyhow::ensure!(
        output.success,
        "Server runtime check failed: {}",
        output.stderr
    );
    if output.stdout.trim() == "isolated" {
        install.state_root = root;
    }
    Ok(install)
}

pub(crate) async fn connect_server_client(
    control: &SshControl,
    home: &str,
) -> anyhow::Result<Arc<Client>> {
    let result: anyhow::Result<Arc<Client>> = async {
        let mut install = prepare_install(control, home).await?;
        if runtime::supports_split(&install) {
            return runtime::connect(control, home, &install).await;
        }
        let client =
            ServerFs::handshake_client(control, home, &install, ClientIdentity::default()).await?;
        let welcome = client.welcome();
        if upgrade_state(&welcome.server_version, &welcome.capabilities) == UpgradeState::Legacy {
            let root = cob_server_bootstrap::remote_state_root(home)?;
            anyhow::ensure!(
                install.state_root == root,
                "Unexpected legacy Server in isolated runtime"
            );
            drop(client);
            install.state_root = isolated_root(&root);
            let next = reconnect_after_upgrade(control, home, &install).await?;
            anyhow::ensure!(
                next.welcome().server_version == install.info.server_version,
                "Isolated Server reports {}, expected {}",
                next.welcome().server_version,
                install.info.server_version
            );
            return Ok(next);
        }
        if request_upgrade(&client).await? {
            return reconnect_after_upgrade(control, home, &install).await;
        }
        Ok(client)
    }
    .await;
    result.map_err(|error| error.context(tr("Server 部署失败").to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_only_negotiates_with_older_capable_daemons() {
        use UpgradeState::*;
        let caps = [cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE.to_string()];
        assert_eq!(upgrade_state(cob_brand::VERSION, &caps), Current);
        assert_eq!(upgrade_state("0.2.6", &[]), Legacy);
        assert_eq!(upgrade_state("0.2.6", &caps), Pending);
        assert_eq!(upgrade_state("99.0.0", &caps), Newer);
        assert_eq!(upgrade_state("dev", &caps), Unknown);
    }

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
}
