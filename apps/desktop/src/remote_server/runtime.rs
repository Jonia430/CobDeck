//! SSH runtime orchestration. The stable channel owns live sessions. The
//! second channel can be drained and replaced without closing either SSH or
//! the session channel. All desktop mutations take RemoteWindow::server_connect.
use super::*;
use cob_server_bootstrap::{
    ServerInstall, ServerTransport, open_role_stream, remote_binary_path, shell_quote,
    verify_server,
};
use cob_server_protocol::{
    CAPABILITY_SERVICE, CAPABILITY_SPLIT_RUNTIME, HostStatus, METHOD_SERVICE_STOP, RuntimeRole,
};

pub(super) fn supports_split(install: &ServerInstall) -> bool {
    install
        .info
        .capabilities
        .iter()
        .any(|c| c == CAPABILITY_SPLIT_RUNTIME)
}

async fn attach(
    control: &SshControl,
    install: &ServerInstall,
    role: RuntimeRole,
) -> anyhow::Result<Arc<Client>> {
    let stream = open_role_stream(control, install, None, role).await?;
    let (channel, _) = Client::connect(stream, ClientIdentity::default()).await?;
    match role {
        RuntimeRole::SessionHost => {
            anyhow::ensure!(channel.is_session_host(), "Session Host protocol mismatch");
            channel.host_status().await?;
        }
        RuntimeRole::Service => {
            let welcome = channel.welcome();
            anyhow::ensure!(
                welcome.capabilities.iter().any(|c| c == CAPABILITY_SERVICE),
                "Workspace service protocol mismatch"
            );
            let health = channel.health().await?;
            anyhow::ensure!(
                health.status == "ok" && health.server_version == welcome.server_version,
                "Server health and handshake versions differ"
            );
        }
        RuntimeRole::Combined => unreachable!(),
    }
    Ok(Arc::new(channel))
}

// A retiring daemon can briefly still own the IPC endpoint. Never signal a
// process by PID, remove another process's lock, or replay a user operation.
async fn attach_after_stop(
    control: &SshControl,
    install: &ServerInstall,
    role: RuntimeRole,
) -> anyhow::Result<Arc<Client>> {
    let mut last_error = None;
    for delay in [100, 300, 600] {
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        match attach(control, install, role).await {
            Ok(client) => return Ok(client),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap())
}

// Keep one previously healthy executable across atomic same-version uploads.
// A hard link shares its inode until the versioned name is replaced. Pinning
// is optional on filesystems without hard links.
async fn remember(control: &SshControl, install: &ServerInstall) {
    let source = shell_quote(&install.binary_path);
    let previous = shell_quote(&format!("{}/service/last-good-server", install.state_root));
    let temp = shell_quote(&format!(
        "{}/service/.pin-{}",
        install.state_root,
        uuid::Uuid::new_v4()
    ));
    let cmd = format!(
        "if [ ! {source} -ef {previous} ] && [ ! -d {previous} ]; then ln {source} {temp} && mv -f {temp} {previous}; fi"
    );
    match ServerTransport::exec(&SshServerTransport::new(control), &cmd).await {
        Ok(result) if result.success => {}
        _ => log::warn!("Unable to retain the previous Server for same-version rollback"),
    }
}

async fn previous_install(
    control: &SshControl,
    home: &str,
    install: &ServerInstall,
    version: &str,
) -> anyhow::Result<ServerInstall> {
    let binary_path = if version == install.info.server_version {
        format!("{}/service/last-good-server", install.state_root)
    } else {
        remote_binary_path(home, version)?
    };
    let info = verify_server(
        &SshServerTransport::new(control),
        &binary_path,
        version,
        install.target,
    )
    .await?;
    let previous = ServerInstall {
        info,
        binary_path,
        uploaded: false,
        sha256: String::new(),
        ..install.clone()
    };
    anyhow::ensure!(
        supports_split(&previous),
        "Previous Server does not support Session Host"
    );
    Ok(previous)
}

async fn start(control: &SshControl, host: &Client, install: &ServerInstall) -> anyhow::Result<()> {
    let service = attach_after_stop(control, install, RuntimeRole::Service).await?;
    anyhow::ensure!(
        service.welcome().server_version == install.info.server_version,
        "Server reports {}, expected {}",
        service.welcome().server_version,
        install.info.server_version
    );
    if let Err(error) = host.bind_service(service.clone()).await {
        // Allow a known-good build to acquire this endpoint after a failed bind.
        let _ = service
            .request_typed::<_, bool>(METHOD_SERVICE_STOP, &())
            .await;
        return Err(error.into());
    }
    Ok(())
}

async fn start_or_restore(
    control: &SshControl,
    home: &str,
    host: &Client,
    install: &ServerInstall,
    previous: Option<&str>,
) -> anyhow::Result<()> {
    if let Err(error) = start(control, host, install).await {
        let Some(version) = previous else {
            return Err(error);
        };
        let restored = async {
            let previous = previous_install(control, home, install, version).await?;
            start(control, host, &previous).await
        }
        .await;
        return match restored {
            Ok(()) => Err(error.context(tr("已恢复上一版 Server，现有会话已保留"))),
            Err(rollback) => Err(error.context(format!(
                "{} {rollback:#}",
                tr("Server 回退失败，现有会话已保留")
            ))),
        };
    }
    remember(control, install).await;
    Ok(())
}

pub(super) async fn connect(
    control: &SshControl,
    home: &str,
    install: &ServerInstall,
) -> anyhow::Result<Arc<Client>> {
    let host = attach(control, install, RuntimeRole::SessionHost).await?;
    let service = attach(control, install, RuntimeRole::Service).await?;
    let welcome = service.welcome();
    let running = welcome.server_version.clone();
    let pending = upgrade_state(&running, &welcome.capabilities) == UpgradeState::Pending;
    host.bind_service(service).await?;
    if pending && host.stop_service().await? {
        if let Err(error) = start_or_restore(control, home, &host, install, Some(&running)).await {
            if host.workspace_channel().is_none() {
                return Err(error);
            }
            log::warn!("Server upgrade: {error:#}");
        }
    } else if running == install.info.server_version {
        remember(control, install).await;
    }
    Ok(host)
}

/// A hard fallback is tied to the exact upload and session channel. A new
/// upload or a reconnect invalidates a pending confirmation.
#[derive(Clone)]
pub(crate) struct HardUpdate {
    pub(crate) reviewed: HostStatus,
    pub(crate) reason: String,
    host: std::sync::Weak<Client>,
    install: ServerInstall,
}

impl HardUpdate {
    pub(crate) fn has_tasks(&self) -> bool {
        !self.reviewed.terminals.is_empty() || !self.reviewed.chats.is_empty()
    }
}

pub(crate) enum UpdateResult {
    Uploaded,
    SoftUpdated,
    Fallback(HardUpdate),
    HardUpdated,
}

fn can_replace(current: &str) -> bool {
    matches!(
        upgrade_state(current, &[]),
        UpgradeState::Current | UpgradeState::Legacy
    )
}

async fn drain(host: &Client) -> anyhow::Result<()> {
    anyhow::ensure!(
        host.stop_service().await?,
        "{}",
        tr("Server 有其他连接或任务正在执行，请稍后重试")
    );
    Ok(())
}

pub(crate) async fn repair_remote(
    remote: &crate::remote::RemoteWindow,
) -> anyhow::Result<UpdateResult> {
    repair_with(remote, reinstall_server(&remote.control, &remote.home)).await
}

pub(crate) async fn repair_with(
    remote: &crate::remote::RemoteWindow,
    upload: impl std::future::Future<Output = anyhow::Result<ServerInstall>>,
) -> anyhow::Result<UpdateResult> {
    let shared = remote.server_connect.lock().await;
    let host = shared
        .as_ref()
        .filter(|c| !c.is_closed() && c.is_session_host());
    let previous = host
        .and_then(|host| host.workspace_channel())
        .map(|s| s.welcome().server_version.clone());
    anyhow::ensure!(
        previous.as_deref().is_none_or(can_replace),
        "{}",
        tr("服务端版本较新，保留当前服务")
    );

    // Upload, checksum and --info verification must all finish before draining
    // anything. A missing local asset or a busy service is never a reason to
    // terminate the session host.
    let install = upload.await?;
    let Some(host) = host else {
        return Ok(UpdateResult::Uploaded);
    };
    anyhow::ensure!(
        supports_split(&install),
        "Server does not support Session Host"
    );
    drain(host).await?;
    match start_or_restore(
        &remote.control,
        &remote.home,
        host,
        &install,
        previous.as_deref(),
    )
    .await
    {
        Ok(()) => Ok(UpdateResult::SoftUpdated),
        Err(error) => {
            let reviewed = host
                .host_status()
                .await
                .map_err(|e| anyhow::anyhow!("{error:#}: {e}"))?;
            anyhow::ensure!(
                reviewed.clients == 1,
                "{} {error:#}",
                tr("Server 有其他连接或任务正在执行，请稍后重试")
            );
            Ok(UpdateResult::Fallback(HardUpdate {
                reviewed,
                reason: format!("{error:#}"),
                host: Arc::downgrade(host),
                install,
            }))
        }
    }
}

pub(crate) async fn hard_update(
    remote: &crate::remote::RemoteWindow,
    attempt: HardUpdate,
) -> anyhow::Result<UpdateResult> {
    use cob_server_bootstrap::{parse_hash_output, remote_hash_command};
    let mut shared = remote.server_connect.lock().await;
    let host = shared
        .as_ref()
        .filter(|c| !c.is_closed() && attempt.host.ptr_eq(&Arc::downgrade(c)))
        .ok_or_else(|| anyhow::anyhow!("{}", tr("会话或连接已变化，请重新上传")))?;
    let control = &remote.control;
    let install = &attempt.install;
    let transport = SshServerTransport::new(control);
    let hash =
        ServerTransport::exec(&transport, &remote_hash_command(&install.binary_path)).await?;
    anyhow::ensure!(
        hash.success && parse_hash_output(&hash.stdout).as_ref() == Some(&install.sha256),
        "{}",
        tr("部署文件已变化，请重新上传")
    );
    verify_server(
        &transport,
        &install.binary_path,
        &install.info.server_version,
        install.target,
    )
    .await?;
    anyhow::ensure!(
        attempt.reviewed.clients == 1 && host.host_status().await? == attempt.reviewed,
        "{}",
        tr("会话或连接已变化，请重新上传")
    );

    let previous = host
        .workspace_channel()
        .map(|s| s.welcome().server_version.clone());
    drain(host).await?;
    // The replacement must be able to start before we terminate any PTYs.
    // If even a fresh service fails its health check, leave the host alone.
    let service = match attach_after_stop(control, install, RuntimeRole::Service).await {
        Ok(service) if service.welcome().server_version == install.info.server_version => service,
        result => {
            if let Some(version) = previous.as_deref()
                && let Ok(saved) = previous_install(control, &remote.home, install, version).await
            {
                let _ = start(control, host, &saved).await;
            }
            result?;
            anyhow::bail!("Server version changed during update");
        }
    };
    if let Err(error) = host.stop_host(&attempt.reviewed).await {
        let _ = host.bind_service(service).await;
        return Err(error.into());
    }
    let next = attach_after_stop(control, install, RuntimeRole::SessionHost).await?;
    next.bind_service(service).await?;
    remember(control, install).await;
    *shared = Some(next);
    Ok(UpdateResult::HardUpdated)
}
