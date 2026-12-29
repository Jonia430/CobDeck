//! Application-owned local server. Windows share the owner, never the
//! per-connection subscription filters or session attachment table.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use cob_server_client::{Client, LocalServer};
use gpui_kit::{App, Global};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::sync::Mutex;

#[derive(Clone)]
pub(crate) struct LocalHost {
    slot: Arc<Mutex<Option<LocalServer>>>,
    state: PathBuf,
}
impl Global for LocalHost {}

impl LocalHost {
    pub(crate) fn for_app(cx: &mut App) -> Self {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::new(crate::prefs::state_dir()));
        }
        cx.global::<Self>().clone()
    }

    pub(crate) fn new(state: PathBuf) -> Self {
        Self {
            slot: Default::default(),
            state,
        }
    }

    #[cfg(test)]
    pub(crate) async fn shutdown_child(&self) {
        let child = self.slot.lock().await.take().unwrap();
        assert!(child.shutdown().await.unwrap().success());
    }

    pub(crate) async fn connect(&self) -> Result<Arc<Client>> {
        let mut slot = self.slot.lock().await;
        if let Some(owner) = slot.as_mut()
            && owner.has_exited()?
        {
            *slot = None;
        }
        if slot.is_none() {
            #[cfg(not(test))]
            let binary = tokio::task::spawn_blocking(|| {
                let exe = std::env::current_exe()?;
                server_binary(exe.parent().context("desktop executable directory")?)
            })
            .await??;
            #[cfg(test)]
            let binary = test_binary().clone();
            let child = launch(&binary, &self.state).await?;
            #[cfg(test)]
            eprintln!(
                "local test server pid={} state={}",
                child.pid(),
                self.state.display()
            );
            *slot = Some(child);
        }
        let owner = slot.as_mut().expect("local server started");
        let client = owner
            .connect()
            .await
            .context("connect to local cobdeck-server")?;
        log::info!("connected to local cobdeck-server pid={}", owner.pid());
        Ok(Arc::new(client))
    }
}

fn server_binary(root: &Path) -> Result<PathBuf> {
    let name = format!("cobdeck-server{}", std::env::consts::EXE_SUFFIX);
    let packaged = root.join("server").join("local").join(cob_brand::VERSION);
    if packaged.try_exists()? || root.join("server/local").try_exists()? {
        let binary = packaged.join(&name);
        let checksum = std::fs::read_to_string(packaged.join(format!("{name}.sha256")))
            .context("missing local server checksum")?;
        let mut digest = Sha256::new();
        let mut file =
            std::fs::File::open(&binary).with_context(|| format!("open {}", binary.display()))?;
        use std::io::Read;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        let actual = digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        ensure!(
            actual.eq_ignore_ascii_case(checksum.trim()),
            "local server checksum mismatch: {}",
            binary.display()
        );
        return Ok(binary);
    }
    // Cargo puts both binaries in the same profile directory. Never search
    // PATH or the current workspace for a program to run.
    let binary = root.join(name);
    ensure!(
        binary.is_file(),
        "missing {} (build cobdeck-server alongside cobdeck)",
        binary.display()
    );
    Ok(binary)
}

async fn launch(binary: &Path, state: &Path) -> Result<LocalServer> {
    let logs = state.join("local-server/logs");
    std::fs::create_dir_all(&logs)?;
    let path = logs.join("server.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    let mut command = Command::new(binary);
    command.stderr(log);
    // A desktop started from another shell must not leak that pane's
    // credentials into new terminals or provider processes.
    for name in [
        "COBDECK_CONTROL_ENDPOINT",
        "COBDECK_CONTROL_TOKEN",
        "COBDECK_PANE_ID",
        "COBDECK_EXE",
    ] {
        command.env_remove(name);
    }
    LocalServer::launch(&mut command, state)
        .await
        .with_context(|| format!("{} (log: {})", binary.display(), path.display()))
}

#[cfg(test)]
fn test_binary() -> &'static PathBuf {
    use std::sync::OnceLock;
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY.get_or_init(|| {
        let profile = Path::new(env!("OUT_DIR"))
            .ancestors()
            .find(|p| p.ends_with("build"))
            .unwrap()
            .parent()
            .unwrap();
        if let Ok(binary) = server_binary(profile) {
            return binary;
        }
        // A clean cargo test -p cobdeck does not build sibling binaries.
        let mut build = std::process::Command::new(env!("CARGO"));
        build
            .args([
                "build",
                "--locked",
                "-p",
                "cobdeck-server",
                "--bin",
                "cobdeck-server",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if profile.ends_with("release") {
            build.arg("--release");
        }
        assert!(build.status().unwrap().success());
        server_binary(profile).unwrap()
    })
}

#[cfg(test)]
pub(crate) fn test_client() -> Arc<Client> {
    let binary = test_binary();
    let (tx, rx) = async_channel::bounded(1);
    crate::runtime::runtime().spawn(async move {
        let dir = tempfile::tempdir().unwrap();
        let mut child = launch(binary, dir.path()).await.unwrap();
        eprintln!(
            "local test server pid={} state={}",
            child.pid(),
            dir.path().display()
        );
        let client = Arc::new(child.connect().await.unwrap());
        let alive = Arc::downgrade(&client);
        let _ = tx.send(client).await;
        while alive.strong_count() != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let _ = child.shutdown().await;
    });
    rx.recv_blocking().expect("local server handshake")
}
