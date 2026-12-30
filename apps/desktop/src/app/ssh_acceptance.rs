//! Opt-in end-to-end test using GPUI test windows, each with a fresh login,
//! an empty state directory and a real desktop session projection.
use super::deferred_restore_tests::{init_gpui, open_remote_window};
use super::DeckApp;
use crate::layout_store::LayoutStore;
use crate::remote::RemoteWindow;
use crate::runtime::runtime;
use cob_server_bootstrap::{
    ServerInstall, ensure_compatible_server, open_stdio_stream_with_ttl, test_support::IsolatedHost,
};
use cob_server_client::{Client, ClientIdentity};
use cob_server_protocol::SessionInput;
use cob_ssh::test_support::real_config;
use cob_workspace::WorkspaceSet;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn saved_config() -> anyhow::Result<cob_ssh::SshConfig> {
    let host = std::env::var("COBDECK_REAL_SSH_HOST")?;
    let user = std::env::var("COBDECK_REAL_SSH_USER")?;
    let port = std::env::var("COBDECK_REAL_SSH_PORT").unwrap_or_else(|_| "22".into()).parse()?;
    let saved = crate::connections::saved_login(&user, &host, port)
        .map_err(anyhow::Error::msg)?
        .ok_or_else(|| anyhow::anyhow!("SSH profile unavailable"))?;
    let mut config = DeckApp::config_for_saved_login(&host, port, saved);
    config.accept_unknown_host_key = false;
    Ok(config)
}

/// Opt in only on a host where deploying the current desktop Server is intended.
#[test]
#[ignore = "uses an existing SSH profile and deploys the real Server"]
fn saved_ssh_server_upgrade() -> anyhow::Result<()> {
    use crate::remote_server::{connect_server_client, deployed_version, reinstall_server};
    let config = saved_config()?;
    runtime().block_on(async {
        let start = crate::remote::connect(config, None).await.map_err(anyhow::Error::msg)?;
        let control = &start.session.control;
        let temp = IsolatedHost::create(control).await?;
        let upload = reinstall_server(control, temp.root()).await;
        temp.cleanup().await?;
        upload?;
        eprintln!("Isolated upload verified");
        for _ in 0..2 {
            let client = connect_server_client(control, &start.home).await?;
            let version = deployed_version(control, &start.home).await?;
            let health = client.health().await?;
            eprintln!("Installed {version}, running {}, {}", health.server_version, health.status);
            assert_eq!(version, cob_brand::VERSION);
            assert_eq!(health.server_version, version);
            assert_eq!(health.status, "ok");
        }
        control.shutdown().await;
        Ok(())
    })
}

struct Desktop {
    app: Entity<DeckApp>,
    window: AnyWindowHandle,
    client: Arc<Client>,
    control: cob_ssh::SshControl,
}

impl Desktop {
    fn open(cx: &mut TestAppContext, home: &str, install: &ServerInstall) -> anyhow::Result<Self> {
        let config = real_config()?;
        let control = runtime()
            .block_on(cob_ssh::connect_control(config.clone()))?
            .control;
        let client = runtime().block_on(async {
            let stream = open_stdio_stream_with_ttl(&control, install, Some(6)).await?;
            Ok::<_, anyhow::Error>(Arc::new(
                Client::connect(stream, ClientIdentity::default()).await?.0,
            ))
        })?;
        let remote = RemoteWindow {
            user: config.user.clone(),
            host: config.host.clone(),
            port: config.port,
            home: home.to_owned(),
            config,
            client: None,
            server_connect: Arc::new(tokio::sync::Mutex::new(Some(client.clone()))),
            control: control.clone(),
        };
        let mut workspaces = WorkspaceSet::default();
        workspaces.add_remote(home)?;
        let (app, cx) = open_remote_window(cx, remote, workspaces, LayoutStore::default());
        let window = cx.update(|window, _| window.window_handle());
        Ok(Self {
            app,
            window,
            client,
            control,
        })
    }

    fn wait_for_terminal(
        &self,
        cx: &TestAppContext,
        title: Option<&str>,
        text: &str,
    ) -> anyhow::Result<String> {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            cx.run_until_parked();
            let ready = cx.read(|cx| {
                let space = self.app.read(cx).current_space()?;
                if title
                    .is_some_and(|title| space.active_tab().is_none_or(|tab| tab.title != title))
                {
                    return None;
                }
                let terminal = space.active_pane()?.terminal()?.read(cx);
                if !terminal.is_connected() || !terminal.control_text(cx).contains(text) {
                    return None;
                }
                Some(terminal.server_session_identity()?.0.to_owned())
            });
            if let Some(id) = ready {
                return Ok(id);
            }
            anyhow::ensure!(
                Instant::now() < until,
                "timed out awaiting remote terminal, title {title:?}, marker {text:?}"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn close(self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            self.app.update(cx, |app, cx| app.kill_all_sessions(cx));
            window.remove_window();
        })
        .unwrap();
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // The projection and tree both own the client. Drop this test login
        // even on a failed assertion so the isolated daemon can time out.
        runtime().block_on(self.control.shutdown());
    }
}

fn exercise_windows(
    cx: &mut TestAppContext,
    home: &str,
    install: &ServerInstall,
) -> anyhow::Result<()> {
    let first = Desktop::open(cx, home, install)?;
    let id = first.wait_for_terminal(cx, None, "")?;
    runtime().block_on(first.client.session_input(
        &id,
        SessionInput::bytes(b"printf 'desktop-%03d\\n' 1 2 3\r"),
    ))?;
    first.wait_for_terminal(cx, None, "desktop-003")?;
    let peer = Desktop::open(cx, home, install)?;
    anyhow::ensure!(peer.wait_for_terminal(cx, None, "desktop-002")? == id);
    cx.update(|cx| {
        first.app.update(cx, |app, cx| {
            let space = app.current_space_mut().unwrap();
            let tab = space.active_tab().unwrap().id.clone();
            space.layout.rename_tab(&tab, "shared-terminal");
            app.persist_layouts(cx);
        })
    });
    anyhow::ensure!(peer.wait_for_terminal(cx, Some("shared-terminal"), "desktop-001")? == id);
    anyhow::ensure!(
        runtime()
            .block_on(peer.client.session_list())?
            .sessions
            .len()
            == 1
    );
    eprintln!("two windows shared a single PTY, numbered output and a tab rename");
    peer.close(cx);
    first.close(cx);
    let reopened = Desktop::open(cx, home, install)?;
    anyhow::ensure!(reopened.wait_for_terminal(cx, Some("shared-terminal"), "desktop-003")? == id);
    anyhow::ensure!(
        runtime()
            .block_on(reopened.client.session_list())?
            .sessions
            .len()
            == 1
    );
    reopened.close(cx);
    eprintln!("fresh desktop state resumed the original PTY after both windows closed");
    Ok(())
}

#[gpui_kit::test]
#[ignore = "requires a dedicated Linux SSH host and COBDECK_REAL_SSH_BINARY"]
fn isolated_ssh_windows(cx: &mut TestAppContext) {
    init_gpui(cx);
    let binary = std::fs::read(std::env::var("COBDECK_REAL_SSH_BINARY").unwrap()).unwrap();
    let control = runtime()
        .block_on(cob_ssh::connect_control(real_config().unwrap()))
        .unwrap()
        .control;
    let host = runtime().block_on(IsolatedHost::create(&control)).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime()
            .block_on(ensure_compatible_server(
                host.transport(),
                host.root(),
                cob_brand::VERSION,
                |_| Ok::<_, anyhow::Error>(binary),
            ))
            .and_then(|install| exercise_windows(cx, host.root(), &install))
    }));
    let cleanup = runtime().block_on(host.cleanup());
    result
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        .unwrap();
    cleanup.unwrap();
}

/// Only touches mktemp's private root. The saved login supplies known-host and
/// authentication configuration. No sessions from the real installation are used.
#[test]
#[ignore = "requires a trusted Linux SSH profile and current Server assets"]
fn isolated_ssh_session_host_update() -> anyhow::Result<()> {
    let config = saved_config()?;
    runtime().block_on(async {
        let connection = cob_ssh::connect_control(config.clone()).await?;
        let control = &connection.control;
        let temp = IsolatedHost::create(control).await?;
        let mut remote = RemoteWindow {
            user: config.user.clone(), host: config.host.clone(), port: config.port,
            home: temp.root().to_owned(), config, client: None, server_connect: Default::default(),
            control: control.clone(),
        };
        let result = exercise_update(&mut remote, &temp).await;
        let client = remote.server_connect.lock().await.take();
        if let Some(client) = client.filter(|c| !c.is_closed() && c.is_session_host()) {
            let review = client.host_status().await?;
            anyhow::ensure!(client.stop_service().await?);
            client.stop_host(&review).await?;
        }
        let cleanup = temp.cleanup().await;
        control.shutdown().await;
        result?;
        cleanup?;
        Ok(())
    })
}

async fn exercise_update(remote: &mut RemoteWindow, temp: &IsolatedHost<'_>) -> anyhow::Result<()> {
    use crate::remote_server::{repair_remote, repair_with, hard_update, UpdateResult};
    use cob_server_bootstrap::{ServerTransport, shell_quote, remote_binary_path};
    use cob_server_protocol::{SessionCreateParams, SessionAttachParams, METHOD_WORKSPACE_OPEN, WorkspaceInfo, OpenWorkspaceParams};

    let host = remote.deploy_server().await?;
    remote.client = Some(host.clone());
    anyhow::ensure!(host.is_session_host());
    let workspace: WorkspaceInfo = host.request_typed(METHOD_WORKSPACE_OPEN, &OpenWorkspaceParams {
        root: temp.root().into()
    }).await?;
    let shell = host.session_create(&SessionCreateParams {
        cwd: Some(workspace.root.clone()), label: Some("isolated-test".into()),
        cols: 90, rows: 24, scrollback: None,
    }).await?.session;
    let id = shell.session_id;
    let mut stream = host.attach_session(&SessionAttachParams {
        session_id: id.clone(), last_acked_seq: None, generation: None,
    },None).await?;
    host.session_input(&id,SessionInput::bytes(b"export COB_TEST_VALUE=retained\r")).await?;
    let before = host.host_status().await?;
    let service_lock = shell_quote(&format!("{}/.cobdeck/service/state/server.lock",temp.root()));
    let inspect = format!("cat {service_lock}");
    let pid = || ServerTransport::exec(temp.transport(), &inspect);
    let first = pid().await?;
    anyhow::ensure!(first.success && first.stdout.contains("pid="));
    anyhow::ensure!(matches!(repair_remote(remote).await?, UpdateResult::SoftUpdated));
    let second = pid().await?;
    anyhow::ensure!(second.success && first.stdout != second.stdout);
    anyhow::ensure!(host.host_status().await? == before && host.health().await?.status == "ok");
    host.session_input(&id,SessionInput::bytes(b"echo UPDATE-$COB_TEST_VALUE\r")).await?;
    tokio::time::timeout(Duration::from_secs(15), async {
        while !stream.frame().visible_text().contains("UPDATE-retained") {
            stream.recv().await?;
        }
        Ok::<_,anyhow::Error>(())
    }).await??;
    eprintln!("Soft update replaced the service, preserving the host, shell environment and stream");

    // A broken staged file must never trigger a hard stop.
    let invalid = cob_server_bootstrap::reinstall_server(temp.transport(), temp.root(),
        cob_brand::VERSION, |_| Ok::<_,anyhow::Error>(b"invalid".to_vec()));
    anyhow::ensure!(repair_with(remote, invalid).await.is_err());
    anyhow::ensure!(pid().await?.stdout == second.stdout && host.host_status().await? == before);

    // The shim passes --info, but refuses service startup until explicitly
    // released. Exercise rollback, hard-update preflight and stale review.
    let live = remote_binary_path(temp.root(), cob_brand::VERSION)?;
    let binary = shell_quote(&format!("{}/original-server",temp.root()));
    let flag = shell_quote(&format!("{}/healthy",temp.root()));
    anyhow::ensure!(ServerTransport::exec(temp.transport(), &format!("ln {} {binary}", shell_quote(&live))).await?.success);
    let shim = format!("#!/bin/sh\nif [ \"$1\" = --attach-service ] && [ ! -f {flag} ]; then exit 1; fi\nexec {binary} \"$@\"\n");
    let upload = cob_server_bootstrap::reinstall_server(temp.transport(),temp.root(),cob_brand::VERSION,
        |_| Ok::<_,anyhow::Error>(shim.into_bytes()));
    let UpdateResult::Fallback(plan) = repair_with(remote, upload).await? else {
        anyhow::bail!("expected a reviewed hard fallback");
    };
    anyhow::ensure!(plan.has_tasks() && plan.reviewed == before && host.health().await?.status == "ok");
    anyhow::ensure!(hard_update(remote,plan.clone()).await.is_err());
    anyhow::ensure!(host.host_status().await? == before && host.health().await?.status == "ok");
    eprintln!("Failed startup rolled back and failed hard-update preflight left the shell running");
    anyhow::ensure!(
        ServerTransport::exec(temp.transport(), &format!("touch {flag}"))
            .await?
            .success
    );
    let mut stale = plan.clone();
    stale.reviewed.terminals.clear();
    anyhow::ensure!(hard_update(remote,stale).await.is_err());
    anyhow::ensure!(host.host_status().await? == before);
    drop(stream);
    anyhow::ensure!(matches!(hard_update(remote,plan).await?, UpdateResult::HardUpdated));
    let next = remote.deploy_server().await?;
    let now = next.host_status().await?;
    anyhow::ensure!(now.pid != before.pid && now.terminals.is_empty());
    anyhow::ensure!(next.health().await?.status == "ok");
    eprintln!("Hard update rejected stale review and restarted only the isolated runtime after confirmation");
    Ok(())
}
