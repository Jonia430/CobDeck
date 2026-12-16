//! In-process SSH server used by application tests in dependent crates.
//!
//! Enabled only through the `test-support` feature. It accepts public-key
//! authentication, answers anchored shell requests and counts the shell
//! channels it has handed out, so UI tests can assert that panes are created
//! on demand rather than all at once.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::rand_core::{TryCryptoRng, TryRng};
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{
    Auth, ChannelOpenHandle, Handler as ServerHandler, Msg, RunningServerHandle, Server as _,
};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::{
    DEFAULT_IDLE_TRANSPORT_TIMEOUT, DEFAULT_MAX_TRANSPORTS, SshAuth, SshConfig, SshSession,
    connect_session,
};

struct TestRng(u64);

impl TryRng for TestRng {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok(self.try_next_u64()? as u32)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        Ok(self.0)
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        for chunk in dst.chunks_mut(8) {
            let value = self.try_next_u64()?.to_le_bytes();
            chunk.copy_from_slice(&value[..chunk.len()]);
        }
        Ok(())
    }
}

impl TryCryptoRng for TestRng {}

#[derive(Clone)]
struct Counters {
    connections: Arc<AtomicUsize>,
    active_connections: Arc<AtomicUsize>,
    shell_requests: Arc<AtomicUsize>,
    channel_opens: Arc<AtomicUsize>,
    hang_shells: Arc<AtomicBool>,
}

struct TestServer {
    counters: Counters,
}

impl russh::server::Server for TestServer {
    type Handler = TestHandler;

    fn new_client(&mut self, _peer: Option<std::net::SocketAddr>) -> Self::Handler {
        self.counters.connections.fetch_add(1, Ordering::SeqCst);
        self.counters
            .active_connections
            .fetch_add(1, Ordering::SeqCst);
        TestHandler {
            counters: self.counters.clone(),
            next_shell_pid: 150,
        }
    }
}

struct TestHandler {
    counters: Counters,
    next_shell_pid: u32,
}

impl Drop for TestHandler {
    fn drop(&mut self) {
        self.counters
            .active_connections
            .fetch_sub(1, Ordering::SeqCst);
    }
}

impl ServerHandler for TestHandler {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn auth_password(&mut self, _user: &str, _password: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        self.counters.channel_opens.fetch_add(1, Ordering::SeqCst);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        self.counters.shell_requests.fetch_add(1, Ordering::SeqCst);
        session.channel_success(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let command = String::from_utf8_lossy(command);
        if let Some((_, anchor)) = command.rsplit_once("COBDECK_SHELL_ANCHOR:")
            && let Some((token, _)) = anchor.split_once(":%s")
        {
            self.counters.shell_requests.fetch_add(1, Ordering::SeqCst);
            if self.counters.hang_shells.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_secs(5)).await;
                return Ok(());
            }
            let pid = self.next_shell_pid;
            self.next_shell_pid += 10;
            let marker = format!(
                "\x1eCOBDECK_SHELL_ANCHOR:{token}:{pid}\tSun Dec 14 14:02:17 2026\t{pid}\tpts/{pid}\x1f"
            );
            session.data(channel, marker.into_bytes())?;
            return Ok(());
        }
        if command.trim() == "pwd" {
            session.data(channel, b"/srv/work\n".to_vec())?;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        }
        session.data(channel, b"exec-ok\n".to_vec())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        let text = String::from_utf8_lossy(data);
        let reply = format!("ECHO:{}\r\n", text.trim_end());
        session.data(channel, reply.into_bytes())?;
        Ok(())
    }
}

/// A local SSH server for UI tests.
pub struct TestSshServer {
    pub config: SshConfig,
    pub connections: Arc<AtomicUsize>,
    pub active_connections: Arc<AtomicUsize>,
    pub shell_requests: Arc<AtomicUsize>,
    pub channel_opens: Arc<AtomicUsize>,
    /// While set, anchored shell requests are accepted but never answered.
    pub hang_shells: Arc<AtomicBool>,
    handle: Option<RunningServerHandle>,
    task: Option<tokio::task::JoinHandle<TcpListener>>,
    dir: PathBuf,
}

impl TestSshServer {
    pub async fn start() -> anyhow::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        Self::start_on(listener).await
    }

    pub async fn start_on(listener: TcpListener) -> anyhow::Result<Self> {
        let port = listener.local_addr()?.port();
        let mut rng = TestRng(0x5eed_1234_abcd_ef01);
        let server_config = Arc::new(russh::server::Config {
            inactivity_timeout: Some(Duration::from_secs(60)),
            keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519)?],
            ..Default::default()
        });
        let counters = Counters {
            connections: Arc::new(AtomicUsize::new(0)),
            active_connections: Arc::new(AtomicUsize::new(0)),
            shell_requests: Arc::new(AtomicUsize::new(0)),
            channel_opens: Arc::new(AtomicUsize::new(0)),
            hang_shells: Arc::new(AtomicBool::new(false)),
        };
        let server_counters = counters.clone();
        let (handle_tx, handle_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut server = TestServer {
                counters: server_counters,
            };
            let running = server.run_on_socket(server_config, &listener);
            let handle = running.handle();
            let _ = handle_tx.send(handle);
            let _ = running.await;
            listener
        });
        let handle = handle_rx.await?;

        let dir = std::env::temp_dir().join(format!("cobdeck-ssh-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let key = PrivateKey::random(&mut rng, Algorithm::Ed25519)?;
        let key_path = dir.join("id_ed25519");
        std::fs::write(&key_path, key.to_openssh(LineEnding::LF)?)?;
        let config = SshConfig {
            host: "127.0.0.1".to_string(),
            port,
            user: "tester".to_string(),
            auth: SshAuth::Key {
                path: key_path,
                passphrase: None,
            },
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: true,
            known_hosts_path: Some(dir.join("known_hosts")),
            known_hosts_fallback_path: None,
            inactivity_timeout: None,
            max_transports: DEFAULT_MAX_TRANSPORTS,
            idle_transport_timeout: DEFAULT_IDLE_TRANSPORT_TIMEOUT,
            shells_per_transport: crate::DEFAULT_SHELLS_PER_TRANSPORT,
        };
        Ok(Self {
            config,
            connections: counters.connections,
            active_connections: counters.active_connections,
            shell_requests: counters.shell_requests,
            channel_opens: counters.channel_opens,
            hang_shells: counters.hang_shells,
            handle: Some(handle),
            task: Some(task),
            dir,
        })
    }

    pub async fn connect(&self) -> anyhow::Result<SshSession> {
        connect_session(self.config.clone()).await
    }

    /// Stop accepting connections and disconnect every client.
    pub fn disconnect_all(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown("test disconnect".to_string());
        }
    }

    /// Shut the server down, wait for its task, and return the freed listener
    /// so a test can restart the same endpoint after a disconnect.
    pub async fn stop_and_take_listener(mut self) -> Option<TcpListener> {
        self.disconnect_all();
        match self.task.take() {
            Some(task) => task.await.ok(),
            None => None,
        }
    }
}

impl Drop for TestSshServer {
    fn drop(&mut self) {
        self.disconnect_all();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
