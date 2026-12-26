//! SSH transport and control channel.
//!
//! The terminal side is deliberately a byte pipe: one session channel carries
//! the PTY and resize events. [`SshControl`] maintains one or more authenticated
//! transports and can open independent shell, exec and SFTP channels across
//! them. All channels must be drained; russh's per-channel queue is bounded.

pub mod ssh_config;
#[cfg(feature = "test-support")]
pub mod test_support;

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Context as _, bail};
use cob_agent::{
    PS_COMMAND, ProcessObservation, ProcessProbe, RegistryAgent, ShellKind, ShellObservation,
    extract_agent_version, interactive_shell_for_anchor_from_ps,
    observe_processes_for_anchor_from_ps, observe_processes_for_single_shell_from_ps,
    quote_shell_token,
};
use cob_session::{SessionHandle, spawn_stream};
use russh::client::{self, Handle};
use russh::keys::known_hosts;
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key, ssh_key};
use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore, mpsc, watch};
use tokio::time::{Instant, sleep, timeout, timeout_at};
use uuid::Uuid;

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Transport setup stages each get their own deadline. TCP/DNS can blackhole,
/// a server can accept the socket and never answer the auth exchange, and a
/// PTY/shell request can be left unanswered; without these the connect task
/// (and the UI's busy state) would hang forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const AUTH_TIMEOUT: Duration = Duration::from_secs(20);
const CHANNEL_SETUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Opening a large restored layout can require several overflow
/// authentications before all pane shells have a channel. Keep that bounded,
/// but separate it from the short per-channel setup deadline.
const SHELL_OPEN_TIMEOUT: Duration = Duration::from_secs(60);
/// OpenSSH's default `MaxSessions` is 10. Long-lived shell and SFTP channels
/// share this connection; at least one slot must remain available for exec
/// probes, Git, search and directory reads.
const TOTAL_CHANNEL_BUDGET: usize = 10;
const SFTP_CHANNEL_BUDGET: usize = 1;
const RESERVED_CONTROL_CHANNELS: usize = 1;
/// Bounds memory held by one terminal whose consumer falls behind. The SSH
/// transport must keep draining the channel; if the backlog reaches this cap
/// only that terminal is failed instead of stalling every sibling channel.
const SHELL_OUTPUT_BACKLOG_LIMIT: usize = 8 * 1024 * 1024;
/// Bound channel teardown so an unhealthy transport cannot keep a failed
/// channel alive while it drains.
const CHANNEL_CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
/// Bound the final drain after a shell closes its channel. A terminal that
/// stops consuming output must not pin a transport slot forever.
const SHELL_FEED_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const TRANSIENT_CHANNEL_RETRY_DELAY: Duration = Duration::from_millis(50);
/// One pooled transport must not consume a caller's whole deadline while a
/// healthy transport is waiting behind it.
const LINK_CHANNEL_TIMEOUT: Duration = Duration::from_secs(3);
/// Every authenticated transport carries at most one interactive shell.
///
/// Keeping one shell per SSH connection means the connection's sshd root is
/// always that pane's process root, so an anchorless pane can still be tracked
/// from process snapshots like the 0.1 shell did. Extra terminals authenticate
/// their own transports instead of sharing one.
const SHELLS_PER_TRANSPORT: usize = 1;
const _: () = assert!(
    SHELLS_PER_TRANSPORT + SFTP_CHANNEL_BUDGET + RESERVED_CONTROL_CHANNELS <= TOTAL_CHANNEL_BUDGET
);
/// Default upper bound on authenticated transports in one pool. With one
/// shell per transport this leaves room for 512 terminals per host; transports
/// are still opened only on demand, so a smaller session never pays for the
/// bound.
pub const DEFAULT_MAX_TRANSPORTS: usize = 512;
/// Default time an idle transport beyond the first is kept before closing.
pub const DEFAULT_IDLE_TRANSPORT_TIMEOUT: Duration = Duration::from_secs(30);
const AUTH_BACKOFF_BASE: Duration = Duration::from_millis(500);
const AUTH_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Retry a server-side ResourceShortage only briefly before reporting a
/// server limit; a saturated sshd would otherwise keep a pane spinning until
/// the 60 s shell-open deadline.
const SERVER_RESOURCE_RETRY_WINDOW: Duration = Duration::from_secs(2);
/// Bound transport teardown so the idle reaper cannot hang on a half-open link.
const LINK_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// The SSH server refused or stopped accepting a new SSH session channel or
/// connection because of a server-side limit (process, pty, login, or
/// `MaxStartups` pressure). This is distinct from the local `max_transports`
/// pool cap.
#[derive(Debug, Clone)]
pub struct ServerLimitError {
    detail: String,
}

impl ServerLimitError {
    fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }

    /// Short explanation suitable for a localized error line.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for ServerLimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SSH server limit: {}", self.detail)
    }
}

impl std::error::Error for ServerLimitError {}

/// Return the server-limit cause in an error chain, if any.
pub fn server_limit_error(error: &anyhow::Error) -> Option<&ServerLimitError> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ServerLimitError>())
}

fn server_limit(detail: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(ServerLimitError::new(detail))
}

fn is_channel_open_timeout(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.to_string().contains("timed out opening SSH channel"))
}

/// Aggregate health of a pooled SSH control connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    /// Every pooled transport is alive and usable.
    Healthy,
    /// At least one transport still works, but another link is dead or
    /// unhealthy.
    Degraded,
    /// No transport is alive; the owner must reconnect the host.
    Down,
}

#[derive(Clone)]
pub enum SshAuth {
    /// Wiped from memory when the config is dropped: a remote window keeps
    /// its config for the whole session to open new tabs.
    Password(cob_secret::SecretString),
    Key {
        path: PathBuf,
        passphrase: Option<cob_secret::SecretString>,
    },
}

impl fmt::Debug for SshAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.write_str("Password(***)"),
            Self::Key { path, passphrase } => f
                .debug_struct("Key")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "***"))
                .finish(),
        }
    }
}

#[derive(Clone)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    /// Trust a host that is not in known_hosts and append its key.
    /// Key mismatches are always rejected.
    pub accept_unknown_host_key: bool,
    /// Override the known_hosts file (tests / portable installs).
    pub known_hosts_path: Option<PathBuf>,
    /// Where to persist a newly trusted key when the standard file cannot be
    /// written. Read-only `~/.ssh/known_hosts` is common when antivirus or a
    /// managed profile blocks writes; the app-owned file keeps the trust so
    /// the host does not need to be accepted again on every connection.
    pub known_hosts_fallback_path: Option<PathBuf>,
    /// Drop the connection after this much total silence from the server.
    /// `None` never disconnects for inactivity: the keepalive probe below
    /// still detects a dead link (three unanswered probes) within ~90 s, so
    /// an idle but healthy session can stay open indefinitely.
    pub inactivity_timeout: Option<Duration>,
    /// Upper bound on authenticated transports kept in one pool.
    pub max_transports: usize,
    /// Idle transports beyond the first are closed after this much time.
    pub idle_transport_timeout: Duration,
}

impl fmt::Debug for SshConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("auth", &self.auth)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("scrollback", &self.scrollback)
            .field("accept_unknown_host_key", &self.accept_unknown_host_key)
            .field("known_hosts_path", &self.known_hosts_path)
            .field("known_hosts_fallback_path", &self.known_hosts_fallback_path)
            .field("inactivity_timeout", &self.inactivity_timeout)
            .field("max_transports", &self.max_transports)
            .field("idle_transport_timeout", &self.idle_transport_timeout)
            .finish()
    }
}

impl SshConfig {
    /// `user@host`, with `:port` appended when the port is not the default.
    /// Two accounts on different ports of the same host must stay distinct in
    /// tab titles and the session picker.
    pub fn label(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }

    /// Resolve `self.host` as an OpenSSH `Host` alias and apply its
    /// `HostName`/`User`/`Port` values.
    ///
    /// The alias is replaced by the resolved host name, so the connection and
    /// `known_hosts` check use the real target. Callers that let the user type
    /// an alias should call this before [`connect_session`]; an explicit form
    /// value should win by being applied after the stanza.
    ///
    /// `IdentityFile` is returned rather than applied: switching the
    /// authentication method is the form's decision.
    pub fn apply_ssh_config(
        &mut self,
        file: &ssh_config::SshConfigFile,
    ) -> Option<ssh_config::SshHostOptions> {
        let options = file.lookup(&self.host)?;
        if let Some(host_name) = &options.host_name {
            self.host.clone_from(host_name);
        }
        if let Some(user) = &options.user {
            self.user.clone_from(user);
        }
        if let Some(port) = options.port {
            self.port = port;
        }
        Some(options)
    }

    /// Load `~/.ssh/config` and apply the stanza for this host, if any.
    pub fn resolve_alias(&mut self) -> Option<ssh_config::SshHostOptions> {
        let file = ssh_config::load_default()?;
        self.apply_ssh_config(&file)
    }
}

struct ClientHandler {
    host: String,
    port: u16,
    /// Files checked for the host key, most authoritative first. The standard
    /// `~/.ssh/known_hosts` comes first; an app-owned fallback may follow so a
    /// key written there survives restarts when the standard file is locked.
    known_hosts_paths: Vec<PathBuf>,
    accept_unknown: bool,
    error: Arc<Mutex<Option<String>>>,
    /// Non-fatal problem that the UI should show once connected, e.g. a host
    /// key that was trusted for the session but could not be persisted.
    warning: Arc<Mutex<Option<String>>>,
}

/// Accept only if one of the candidate files already records this key.
///
/// A malformed or unreadable file must not hide a key recorded in the next
/// candidate, so its error is remembered and the search continues. Only a key
/// *mismatch* (`KeyChanged`) is immediately fatal, and a mismatch in any
/// candidate stays fatal: a fallback must never mask a changed host key. When
/// no candidate could be consulted at all, the first error is returned.
fn check_known_hosts_paths(
    paths: &[PathBuf],
    host: &str,
    port: u16,
    public_key: &ssh_key::PublicKey,
) -> Result<bool, russh::keys::Error> {
    let mut first_error: Option<russh::keys::Error> = None;
    let mut consulted = false;
    for path in paths {
        match known_hosts::check_known_hosts_path(host, port, public_key, path) {
            Ok(true) => return Ok(true),
            Ok(false) => consulted = true,
            // A changed host key is always fatal, including when it is found
            // in the fallback file.
            Err(error @ russh::keys::Error::KeyChanged { .. }) => return Err(error),
            Err(error) => {
                log::warn!(
                    "could not read known_hosts candidate {}: {error}",
                    path.display()
                );
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    if !consulted && let Some(error) = first_error {
        return Err(error);
    }
    Ok(false)
}

/// Try every candidate until one accepts the key. Returns the path that was
/// written, or the last error with the path it belongs to.
fn learn_known_hosts_paths(
    paths: &[PathBuf],
    host: &str,
    port: u16,
    public_key: &ssh_key::PublicKey,
) -> Result<PathBuf, (PathBuf, russh::keys::Error)> {
    let mut last_error = None;
    for path in paths {
        match known_hosts::learn_known_hosts_path(host, port, public_key, path) {
            Ok(()) => return Ok(path.clone()),
            Err(error) => last_error = Some((path.clone(), error)),
        }
    }
    // `paths` is never empty (the caller always adds the standard file).
    Err(last_error.expect("known_hosts candidates are never empty"))
}

impl client::Handler for ClientHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let owned_key;
        let public_key = match key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => key,
            russh::keys::PublicKeyOrCertificate::Certificate(cert) => {
                owned_key = ssh_key::PublicKey::new(cert.public_key().clone(), "");
                &owned_key
            }
        };

        match check_known_hosts_paths(&self.known_hosts_paths, &self.host, self.port, public_key) {
            Ok(true) => Ok(true),
            Ok(false) if self.accept_unknown => {
                // The user already accepted this key. Persisting it can fail
                // (read-only profile, sandboxed launch, a locked file); that
                // must not turn an explicit trust decision into a connection
                // failure. The session proceeds and the next connection asks
                // again.
                match learn_known_hosts_paths(
                    &self.known_hosts_paths,
                    &self.host,
                    self.port,
                    public_key,
                ) {
                    Ok(path) => {
                        // The standard file is preferred; a fallback write is
                        // worth a log line so a locked profile can be fixed.
                        if self.known_hosts_paths.first() != Some(&path) {
                            log::info!(
                                "saved the {}:{} host key to the fallback known_hosts {}",
                                self.host,
                                self.port,
                                path.display()
                            );
                        }
                    }
                    Err((_path, error)) => {
                        let candidates = self
                            .known_hosts_paths
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(" or ");
                        let message = format!(
                            "Trusted {}:{} for this session, but could not save the key to {candidates}: {error}",
                            self.host, self.port
                        );
                        log::warn!("{message}");
                        *self.warning.lock().await = Some(message);
                    }
                }
                Ok(true)
            }
            Ok(false) => {
                let fingerprint = public_key.fingerprint(ssh_key::HashAlg::Sha256);
                *self.error.lock().await = Some(format!(
                    "Unknown host key for {}:{} ({fingerprint}). Enable \"Trust new host key\" to add it.",
                    self.host, self.port
                ));
                Ok(false)
            }
            Err(error) => {
                *self.error.lock().await = Some(format!("Host key verification failed: {error}"));
                Ok(false)
            }
        }
    }
}

/// A connected SSH session: the terminal pipe plus the window's transport pool.
pub struct SshSession {
    pub terminal: SessionHandle,
    pub control: SshControl,
    /// Pooled transport that carries this shell channel. An anchorless shell
    /// probes on this exact transport so its connection root is the pane's
    /// own sshd root rather than an unrelated pooled transport.
    pub link: ShellLink,
    /// Peer address resolved for this connection. Used only for display, so
    /// reconnecting to the same account later keeps the `(ip)` suffix stable.
    pub remote_ip: Option<String>,
    /// Non-fatal connection issue worth showing in the UI, such as a trusted
    /// host key that could not be written to known_hosts.
    pub warning: Option<String>,
}

/// A pane-owned remote shell identity. A PID alone can be reused after the
/// original shell exits, so probes also compare its process start time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellAnchor {
    pub pid: u32,
    pub started_at: String,
    pub session: u32,
    pub tty: String,
}

impl From<ShellObservation> for ShellAnchor {
    fn from(shell: ShellObservation) -> Self {
        Self {
            pid: shell.pid,
            started_at: shell.started_at,
            session: shell.session,
            tty: shell.tty,
        }
    }
}

/// Opaque handle to the transport that carries one shell channel.
#[derive(Clone)]
pub struct ShellLink {
    link: Arc<SshLink>,
}

#[derive(Clone)]
pub struct SshControl {
    inner: Arc<ControlInner>,
}

struct ControlInner {
    config: SshConfig,
    closed: AtomicBool,
    /// Keeps channel-open work and shutdown from crossing. Readers may open
    /// concurrently; shutdown takes the write side before closing transports,
    /// so no channel can be returned after shutdown completes.
    lifecycle: RwLock<()>,
    /// One authenticated transport per `MaxSessions` window plus in-flight
    /// growth reservations. The first link is created by `connect_session`;
    /// more are added when long-lived shells exhaust its channel budget. Only
    /// brief, non-async critical sections use this lock so the UI can inspect
    /// transport health synchronously.
    pool: std::sync::Mutex<PoolState>,
    /// Serializes overflow authentication for shared channel kinds so a burst
    /// of SFTP/control requests reuses the capacity of the newly added link
    /// instead of opening one each. Shells need one dedicated transport per
    /// terminal and reserve slots independently, so they do not hold this
    /// lock across network authentication.
    grow: Mutex<()>,
    /// Cached SFTP subsystem plus the channel permit that keeps the live-channel
    /// budget reserved while it exists.
    sftp: Mutex<Option<(Arc<SftpSession>, ChannelLease, Arc<SshLink>)>>,
    /// Serializes SFTP subsystem opens without holding the cache lock while
    /// acquiring `lifecycle` (shutdown takes them in the opposite order).
    sftp_open: Mutex<()>,
    /// Backoff after failed overflow authentication.
    auth_backoff: std::sync::Mutex<AuthBackoff>,
}

#[derive(Default)]
struct PoolState {
    links: Vec<Arc<SshLink>>,
    /// Transport slots reserved by in-flight overflow opens. Counting these
    /// alongside `links` keeps `max_transports` strict while independent shell
    /// opens authenticate concurrently.
    pending_grows: usize,
}

/// Keeps a reserved transport slot while an overflow transport is connecting.
/// Dropping it (on failure or cancellation) releases the slot.
struct TransportReservation {
    inner: Option<Arc<ControlInner>>,
}

impl TransportReservation {
    /// Publish the authenticated link and release its reservation atomically,
    /// so concurrent opens cannot observe an overshoot or a false limit.
    fn publish(mut self, link: Arc<SshLink>) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let mut pool = inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.links.push(link);
        pool.pending_grows = pool.pending_grows.saturating_sub(1);
    }
}

impl Drop for TransportReservation {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let mut pool = inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.pending_grows = pool.pending_grows.saturating_sub(1);
    }
}

#[derive(Default)]
struct AuthBackoff {
    failures: u32,
    next_attempt: Option<Instant>,
}

#[derive(Default)]
struct LinkState {
    retiring: bool,
    idle_since: Option<std::time::Instant>,
}

/// A session channel that sends CHANNEL_CLOSE if the open future is dropped
/// or returns early. A plain `russh::Channel` has no `Drop` that tells the
/// server to release the session, so a cancelled or failed open would
/// otherwise leak a server-side session slot on the shared transport.
struct PendingChannel {
    channel: Option<Channel<russh::client::Msg>>,
}

impl PendingChannel {
    fn new(channel: Channel<russh::client::Msg>) -> Self {
        Self {
            channel: Some(channel),
        }
    }

    fn channel_mut(&mut self) -> &mut Channel<russh::client::Msg> {
        self.channel
            .as_mut()
            .expect("pending shell channel must be present")
    }

    fn into_channel(mut self) -> Channel<russh::client::Msg> {
        self.channel
            .take()
            .expect("pending shell channel must be present")
    }
}

impl Drop for PendingChannel {
    fn drop(&mut self) {
        if let Some(channel) = self.channel.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = channel.close().await;
            });
        }
    }
}

struct SshLink {
    /// The handle is shared behind a brief synchronous lock: channel opens
    /// clone the `Arc` and await without holding the lock, so a hung transport
    /// cannot serialize concurrent opens or health checks.
    handle: std::sync::Mutex<Option<Arc<Handle<ClientHandler>>>>,
    budget: ChannelBudget,
    /// Set when the server reports that this transport has reached its session
    /// limit. New channel requests then use a fresh transport instead of
    /// repeatedly retrying a known-saturated one.
    session_limit_reached: AtomicBool,
    /// A timed-out or otherwise broken transport. It is skipped by new
    /// channel opens and reported as unavailable.
    unhealthy: AtomicBool,
    /// This transport has opened its one interactive shell. A shell slot is
    /// single-shot: even after that shell ends the transport is never reused
    /// for another shell, so every terminal gets its own connection.
    shell_used: AtomicBool,
    /// Broadcast when the link can no longer serve channels. Every channel
    /// lease holds a receiver so a failed transport fails its existing
    /// channels immediately instead of leaving them waiting on dead I/O.
    failed: watch::Sender<bool>,
    state: std::sync::Mutex<LinkState>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChannelKind {
    Shell,
    Sftp,
    Control,
}

struct ChannelLease {
    _category: Option<OwnedSemaphorePermit>,
    _total: OwnedSemaphorePermit,
    link_failed: watch::Receiver<bool>,
}

struct OpenedSessionChannel {
    channel: Channel<russh::client::Msg>,
    lease: ChannelLease,
    link: Arc<SshLink>,
}

#[derive(Default)]
struct ExistingLinkScan {
    opened: Option<OpenedSessionChannel>,
    last_error: Option<anyhow::Error>,
}

enum TransportReserveOutcome {
    Reserved(TransportReservation),
    LimitReached { growth_in_flight: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChannelRejection {
    SessionLimit,
    ResourceShortage,
}

struct ChannelBudget {
    total: Arc<Semaphore>,
    shells: Arc<Semaphore>,
    sftp: Arc<Semaphore>,
}

impl ChannelBudget {
    fn new() -> Self {
        Self {
            total: Arc::new(Semaphore::new(TOTAL_CHANNEL_BUDGET)),
            shells: Arc::new(Semaphore::new(SHELLS_PER_TRANSPORT)),
            sftp: Arc::new(Semaphore::new(SFTP_CHANNEL_BUDGET)),
        }
    }

    fn try_acquire(
        &self,
        kind: ChannelKind,
        link_failed: watch::Receiver<bool>,
    ) -> Option<ChannelLease> {
        // Category permits are acquired before the total so a waiting shell
        // cannot retain one of the control slots while its shell cap is full.
        let category = match kind {
            ChannelKind::Shell => Some(self.shells.clone().try_acquire_owned().ok()?),
            ChannelKind::Sftp => Some(self.sftp.clone().try_acquire_owned().ok()?),
            ChannelKind::Control => None,
        };
        let total = self.total.clone().try_acquire_owned().ok()?;
        Some(ChannelLease {
            _category: category,
            _total: total,
            link_failed,
        })
    }

    fn has_capacity(&self, kind: ChannelKind) -> bool {
        self.has_category_capacity(kind) && self.total.available_permits() > 0
    }

    fn has_category_capacity(&self, kind: ChannelKind) -> bool {
        match kind {
            ChannelKind::Shell => self.shells.available_permits() > 0,
            ChannelKind::Sftp => self.sftp.available_permits() > 0,
            ChannelKind::Control => true,
        }
    }
}

impl SshLink {
    fn new(handle: Handle<ClientHandler>) -> Self {
        let (failed, _) = watch::channel(false);
        Self {
            handle: std::sync::Mutex::new(Some(Arc::new(handle))),
            budget: ChannelBudget::new(),
            session_limit_reached: AtomicBool::new(false),
            unhealthy: AtomicBool::new(false),
            shell_used: AtomicBool::new(false),
            failed,
            state: std::sync::Mutex::new(LinkState::default()),
        }
    }

    fn handle(&self) -> Option<Arc<Handle<ClientHandler>>> {
        self.handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn try_acquire(&self, kind: ChannelKind) -> Option<ChannelLease> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.retiring
            || self.session_limit_reached.load(Ordering::SeqCst)
            || self.unhealthy.load(Ordering::SeqCst)
            || (kind == ChannelKind::Shell && self.shell_used.load(Ordering::SeqCst))
        {
            return None;
        }
        self.budget.try_acquire(kind, self.failed.subscribe())
    }

    /// Reserve a channel on a newly authenticated link before it is published
    /// into the pool. The link is fresh, so health checks are not needed.
    fn acquire_on_new_link(&self, kind: ChannelKind) -> Option<ChannelLease> {
        self.budget.try_acquire(kind, self.failed.subscribe())
    }

    /// Mark the transport's single shell slot consumed only after the shell
    /// channel, PTY and shell request all succeeded. A transient channel or
    /// PTY failure releases the lease without poisoning the transport.
    fn mark_shell_used(&self) {
        self.shell_used.store(true, Ordering::SeqCst);
    }

    fn has_capacity(&self, kind: ChannelKind) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !state.retiring
            && !self.session_limit_reached.load(Ordering::SeqCst)
            && !self.unhealthy.load(Ordering::SeqCst)
            && !(kind == ChannelKind::Shell && self.shell_used.load(Ordering::SeqCst))
            && self.budget.has_capacity(kind)
    }

    /// The link still has room in this channel's category; only the shared
    /// total budget is temporarily held (usually by a short control exec).
    fn has_category_capacity(&self, kind: ChannelKind) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !state.retiring
            && !self.session_limit_reached.load(Ordering::SeqCst)
            && !self.unhealthy.load(Ordering::SeqCst)
            && !(kind == ChannelKind::Shell && self.shell_used.load(Ordering::SeqCst))
            && self.budget.has_category_capacity(kind)
    }

    fn reach_session_limit(&self) {
        self.session_limit_reached.store(true, Ordering::SeqCst);
    }

    fn at_session_limit(&self) -> bool {
        self.session_limit_reached.load(Ordering::SeqCst)
    }

    fn mark_unhealthy(&self) {
        if self.unhealthy.swap(true, Ordering::SeqCst) {
            return;
        }
        self.failed.send_replace(true);
    }

    fn is_unhealthy(&self) -> bool {
        self.unhealthy.load(Ordering::SeqCst)
    }

    fn is_retiring(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retiring
    }

    /// Fresh liveness check. The handle lock is only held long enough to clone
    /// the handle, so this never returns a stale cached value.
    fn is_alive_now(&self) -> bool {
        self.handle().is_some_and(|handle| !handle.is_closed())
    }

    /// A transport that can still open new channels and should accept cached
    /// subsystems.
    fn is_usable(&self) -> bool {
        !self.is_unhealthy() && !self.is_retiring() && self.is_alive_now()
    }

    fn is_connected(&self) -> bool {
        self.is_alive_now()
    }

    async fn open_channel(&self, deadline: Instant) -> anyhow::Result<Channel<russh::client::Msg>> {
        let Some(handle) = self.handle() else {
            bail!("SSH connection is closed; reconnect required");
        };
        let now = Instant::now();
        if now >= deadline {
            bail!("timed out opening SSH channel");
        }
        // Distinguish a timeout caused by this link's own probe cap from one
        // caused by a short caller deadline. Caller timeouts must not poison
        // a link that simply did not get enough time.
        let caller_bound = deadline <= now + LINK_CHANNEL_TIMEOUT;
        let attempt_deadline = channel_setup_deadline(deadline).min(now + LINK_CHANNEL_TIMEOUT);
        let mut link_failed = self.failed.subscribe();
        let attempt = timeout_at(attempt_deadline, handle.channel_open_session());
        let opened = tokio::select! {
            biased;
            _ = wait_link_failed(&mut link_failed) => {
                bail!("SSH transport became unavailable");
            }
            result = attempt => result,
        };
        match opened {
            Ok(Ok(channel)) => Ok(channel),
            Ok(Err(error)) => {
                // Ordinary channel-open failures (session limit, resource
                // shortage) are decisions about this link's capacity. Any
                // other russh error means the transport/session loop itself
                // failed, so stop using this link for later panes as well.
                let channel_decision = matches!(&error, russh::Error::ChannelOpenFailure(_));
                if handle.is_closed() || !channel_decision {
                    self.mark_unhealthy();
                }
                Err(anyhow::Error::new(error).context("server refused an SSH session channel"))
            }
            Err(_) => {
                let closed = handle.is_closed();
                if closed || !caller_bound {
                    self.mark_unhealthy();
                }
                bail!("timed out opening SSH channel")
            }
        }
    }

    async fn shutdown(&self) {
        self.failed.send_replace(true);
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = timeout(
                LINK_SHUTDOWN_TIMEOUT,
                handle.disconnect(russh::Disconnect::ByApplication, "", "en"),
            )
            .await;
        }
    }
}

impl SshControl {
    fn new(config: SshConfig, handle: Handle<ClientHandler>) -> Self {
        let idle_timeout = config.idle_transport_timeout;
        let inner = Arc::new(ControlInner {
            config,
            closed: AtomicBool::new(false),
            lifecycle: RwLock::new(()),
            pool: std::sync::Mutex::new(PoolState {
                links: vec![Arc::new(SshLink::new(handle))],
                pending_grows: 0,
            }),
            grow: Mutex::new(()),
            sftp: Mutex::new(None),
            sftp_open: Mutex::new(()),
            auth_backoff: std::sync::Mutex::new(AuthBackoff::default()),
        });
        if !idle_timeout.is_zero()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let weak = Arc::downgrade(&inner);
            runtime.spawn(async move {
                let sweep =
                    (idle_timeout / 4).clamp(Duration::from_millis(25), Duration::from_secs(5));
                loop {
                    sleep(sweep).await;
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    // A closed pool never reopens; stop waking up for it even
                    // while stray `SshControl` clones keep it alive.
                    if inner.closed.load(Ordering::SeqCst) {
                        break;
                    }
                    reap_idle_transports(&inner, idle_timeout).await;
                }
            });
        }
        Self { inner }
    }

    pub fn config(&self) -> &SshConfig {
        &self.inner.config
    }

    fn links_snapshot(&self) -> Vec<Arc<SshLink>> {
        let pool = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.links.clone()
    }

    /// Health of the whole pool. Only alive, non-unhealthy links count as
    /// usable, so a pool whose remaining transports are all unhealthy is
    /// `Down` and its owner must reconnect.
    pub async fn connection_state(&self) -> ConnectionState {
        self.connection_state_now()
    }

    /// Non-blocking variant for synchronous UI state.
    pub fn connection_state_now(&self) -> ConnectionState {
        if self.inner.closed.load(Ordering::SeqCst) {
            return ConnectionState::Down;
        }
        let links = self.links_snapshot();
        let mut usable = 0usize;
        let mut degraded = false;
        for link in links {
            if link.is_alive_now() && !link.is_unhealthy() && !link.is_retiring() {
                usable += 1;
            } else {
                degraded = true;
            }
        }
        if usable == 0 {
            ConnectionState::Down
        } else if degraded {
            ConnectionState::Degraded
        } else {
            ConnectionState::Healthy
        }
    }

    pub fn is_connected_now(&self) -> bool {
        self.connection_state_now() != ConnectionState::Down
    }

    pub async fn is_connected(&self) -> bool {
        self.connection_state().await != ConnectionState::Down
    }

    fn live_links(&self) -> Vec<Arc<SshLink>> {
        let mut pool = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.links.retain(|link| link.is_connected());
        pool.links.clone()
    }

    fn transport_limit(&self) -> usize {
        self.inner.config.max_transports.max(1)
    }

    fn try_reserve_transport(&self) -> TransportReserveOutcome {
        let max_transports = self.transport_limit();
        let mut pool = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.links.retain(|link| link.is_connected());
        if pool.links.len().saturating_add(pool.pending_grows) >= max_transports {
            return TransportReserveOutcome::LimitReached {
                growth_in_flight: pool.pending_grows > 0 && pool.links.len() < max_transports,
            };
        }
        pool.pending_grows += 1;
        TransportReserveOutcome::Reserved(TransportReservation {
            inner: Some(Arc::clone(&self.inner)),
        })
    }

    async fn open_session_at(
        &self,
        kind: ChannelKind,
        deadline: Instant,
    ) -> anyhow::Result<OpenedSessionChannel> {
        let _lifecycle = self.inner.lifecycle.read().await;
        self.open_session_at_locked(kind, deadline).await
    }

    async fn open_session_at_locked(
        &self,
        kind: ChannelKind,
        deadline: Instant,
    ) -> anyhow::Result<OpenedSessionChannel> {
        let mut shortage_deadline: Option<Instant> = None;
        loop {
            if self.inner.closed.load(Ordering::SeqCst) {
                bail!("SSH connection is closed; reconnect required");
            }
            if Instant::now() >= deadline {
                bail!("timed out opening an SSH channel");
            }
            let links = self.live_links();
            if links.is_empty() {
                bail!("SSH connection is closed; reconnect required");
            }

            let mut any_local_capacity = false;
            let mut waiting_for_total_budget = false;
            let mut saw_session_limit = false;
            let mut saw_unhealthy = false;
            let mut saw_resource_shortage = false;
            let mut last_error = None;
            for link in links {
                if Instant::now() >= deadline {
                    return Err(last_error
                        .unwrap_or_else(|| anyhow::anyhow!("timed out opening an SSH channel")));
                }
                if link.at_session_limit() {
                    saw_session_limit = true;
                    continue;
                }
                if link.is_unhealthy() {
                    saw_unhealthy = true;
                    continue;
                }
                if !link.has_capacity(kind) {
                    if link.has_category_capacity(kind) {
                        waiting_for_total_budget = true;
                    }
                    continue;
                }
                any_local_capacity = true;
                let Some(lease) = link.try_acquire(kind) else {
                    continue;
                };
                match link.open_channel(deadline).await {
                    Ok(channel) => {
                        return Ok(OpenedSessionChannel {
                            channel,
                            lease,
                            link,
                        });
                    }
                    Err(error) => {
                        drop(lease);
                        if Instant::now() >= deadline {
                            return Err(error);
                        }
                        match channel_rejection(&error) {
                            Some(ChannelRejection::SessionLimit) => {
                                log::warn!(
                                    "SSH {}: transport refused another session channel; rotating to another transport",
                                    self.inner.config.label()
                                );
                                link.reach_session_limit();
                                saw_session_limit = true;
                            }
                            Some(ChannelRejection::ResourceShortage) => {
                                saw_resource_shortage = true;
                            }
                            None => {
                                if link.is_unhealthy() {
                                    saw_unhealthy = true;
                                }
                                last_error = Some(error);
                            }
                        }
                    }
                }
            }

            // The server is authoritative when it reports a lower MaxSessions
            // than our conservative local budget. Grow for every channel kind,
            // so even MaxSessions=1 keeps control and SFTP usable alongside
            // long-lived shells. An unhealthy link is replaced like a full one.
            if Instant::now() >= deadline {
                return Err(last_error
                    .unwrap_or_else(|| anyhow::anyhow!("timed out opening an SSH channel")));
            }
            if saw_session_limit
                || saw_unhealthy
                || (matches!(kind, ChannelKind::Shell)
                    && !any_local_capacity
                    && !waiting_for_total_budget)
            {
                match self.open_overflow_channel(kind, deadline).await {
                    Ok(opened) => return Ok(opened),
                    Err(error)
                        if channel_rejection(&error)
                            == Some(ChannelRejection::ResourceShortage)
                            && Instant::now() < deadline =>
                    {
                        let limit_deadline = *shortage_deadline
                            .get_or_insert_with(|| Instant::now() + SERVER_RESOURCE_RETRY_WINDOW);
                        if Instant::now() >= limit_deadline {
                            return Err(server_limit(
                                "server ran out of resources for a new SSH session channel (process, pty, or memory limit)",
                            ));
                        }
                        sleep(TRANSIENT_CHANNEL_RETRY_DELAY).await;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            if let Some(error) = last_error {
                return Err(error);
            }
            if saw_resource_shortage {
                let limit_deadline = *shortage_deadline
                    .get_or_insert_with(|| Instant::now() + SERVER_RESOURCE_RETRY_WINDOW);
                if Instant::now() >= deadline || Instant::now() >= limit_deadline {
                    return Err(server_limit(
                        "server ran out of resources for new SSH session channels (process, pty, or memory limit)",
                    ));
                }
                sleep(TRANSIENT_CHANNEL_RETRY_DELAY).await;
                continue;
            }
            if Instant::now() >= deadline {
                let name = match kind {
                    ChannelKind::Shell => "shell",
                    ChannelKind::Sftp => "SFTP",
                    ChannelKind::Control => "control",
                };
                bail!("SSH channel budget exhausted while waiting for {name}");
            }
            sleep(Duration::from_millis(10)).await;
        }
    }

    async fn open_overflow_channel(
        &self,
        kind: ChannelKind,
        deadline: Instant,
    ) -> anyhow::Result<OpenedSessionChannel> {
        match kind {
            ChannelKind::Shell => self.open_overflow_shell_channel(deadline).await,
            ChannelKind::Sftp | ChannelKind::Control => {
                self.open_overflow_shared_channel(kind, deadline).await
            }
        }
    }

    /// Interactive shells each require their own transport, so they reserve a
    /// slot and authenticate without waiting behind a global grow lock. Other
    /// shell opens make progress in parallel; a shared-capacity grow that was
    /// already in flight is allowed to finish before reporting the cap so its
    /// new link can still supply an unused shell slot.
    async fn open_overflow_shell_channel(
        &self,
        deadline: Instant,
    ) -> anyhow::Result<OpenedSessionChannel> {
        let kind = ChannelKind::Shell;
        // A closed pane leaves an idle single-use shell transport behind.
        // Reclaim those before growing so a server at its connection/login
        // limit can accept the replacement without waiting for the idle sweep.
        reap_idle_shell_transports(&self.inner).await;
        loop {
            if self.inner.closed.load(Ordering::SeqCst) {
                bail!("SSH connection is closed; reconnect required");
            }
            if Instant::now() >= deadline {
                bail!("timed out opening an SSH channel");
            }
            let scan = self.scan_existing_links(kind, deadline).await?;
            if let Some(opened) = scan.opened {
                return Ok(opened);
            }
            let reservation = match self.try_reserve_transport() {
                TransportReserveOutcome::Reserved(reservation) => reservation,
                TransportReserveOutcome::LimitReached {
                    growth_in_flight: true,
                } => {
                    sleep(Duration::from_millis(10)).await;
                    continue;
                }
                TransportReserveOutcome::LimitReached {
                    growth_in_flight: false,
                } => {
                    if let Some(error) = scan.last_error {
                        return Err(error);
                    }
                    let max_transports = self.transport_limit();
                    bail!(
                        "SSH transport limit reached ({max_transports}); close a shell or raise max_transports"
                    );
                }
            };
            return self
                .connect_overflow_transport(kind, deadline, reservation)
                .await;
        }
    }

    /// SFTP and control channels can share a newly grown transport, so keep
    /// serializing their overflow path and rescan after acquiring the lock.
    async fn open_overflow_shared_channel(
        &self,
        kind: ChannelKind,
        deadline: Instant,
    ) -> anyhow::Result<OpenedSessionChannel> {
        let kind_name = match kind {
            ChannelKind::Shell => "shell",
            ChannelKind::Sftp => "SFTP",
            ChannelKind::Control => "control",
        };
        log::debug!(
            "SSH {}: waiting for transport grow lock ({kind_name})",
            self.inner.config.label()
        );
        let _grow = timeout_at(deadline, self.inner.grow.lock())
            .await
            .map_err(|_| anyhow::anyhow!("timed out waiting for another SSH transport to open"))?;
        log::debug!(
            "SSH {}: acquired transport grow lock ({kind_name})",
            self.inner.config.label()
        );
        if self.inner.closed.load(Ordering::SeqCst) {
            bail!("SSH connection is closed; reconnect required");
        }
        if Instant::now() >= deadline {
            bail!("timed out opening an SSH channel");
        }
        loop {
            // Another caller may have added a link while this caller waited
            // for the grow lock. Always rescan before authenticating.
            let scan = self.scan_existing_links(kind, deadline).await?;
            if let Some(opened) = scan.opened {
                return Ok(opened);
            }
            let reservation = match self.try_reserve_transport() {
                TransportReserveOutcome::Reserved(reservation) => reservation,
                TransportReserveOutcome::LimitReached {
                    growth_in_flight: true,
                } => {
                    if Instant::now() >= deadline {
                        bail!("timed out opening an SSH channel");
                    }
                    sleep(Duration::from_millis(10)).await;
                    continue;
                }
                TransportReserveOutcome::LimitReached {
                    growth_in_flight: false,
                } => {
                    if let Some(error) = scan.last_error {
                        return Err(error);
                    }
                    let max_transports = self.transport_limit();
                    bail!(
                        "SSH transport limit reached ({max_transports}); close a shell or raise max_transports"
                    );
                }
            };
            return self
                .connect_overflow_transport(kind, deadline, reservation)
                .await;
        }
    }

    async fn scan_existing_links(
        &self,
        kind: ChannelKind,
        deadline: Instant,
    ) -> anyhow::Result<ExistingLinkScan> {
        let mut scan = ExistingLinkScan::default();
        let mut shortage_error = None;
        for link in self.live_links() {
            if Instant::now() >= deadline {
                return Err(scan
                    .last_error
                    .take()
                    .unwrap_or_else(|| anyhow::anyhow!("timed out opening an SSH channel")));
            }
            if link.at_session_limit() || link.is_unhealthy() {
                continue;
            }
            if !link.has_capacity(kind) {
                continue;
            }
            let Some(lease) = link.try_acquire(kind) else {
                continue;
            };
            match link.open_channel(deadline).await {
                Ok(channel) => {
                    scan.opened = Some(OpenedSessionChannel {
                        channel,
                        lease,
                        link,
                    });
                    return Ok(scan);
                }
                Err(error) => {
                    drop(lease);
                    match channel_rejection(&error) {
                        Some(ChannelRejection::SessionLimit) => {
                            log::warn!(
                                "SSH {}: transport refused another session channel while rescanning; rotating",
                                self.inner.config.label()
                            );
                            link.reach_session_limit();
                        }
                        Some(ChannelRejection::ResourceShortage) => {
                            shortage_error = Some(error);
                        }
                        None => {
                            // A broken/refusing link must not stop the rescan
                            // from trying the remaining links or a fresh
                            // transport.
                            scan.last_error = Some(error);
                        }
                    }
                }
            }
        }
        if let Some(error) = shortage_error {
            return Err(error);
        }
        if Instant::now() >= deadline {
            return Err(scan
                .last_error
                .take()
                .unwrap_or_else(|| anyhow::anyhow!("timed out opening an SSH channel")));
        }
        Ok(scan)
    }

    async fn connect_overflow_transport(
        &self,
        kind: ChannelKind,
        deadline: Instant,
        reservation: TransportReservation,
    ) -> anyhow::Result<OpenedSessionChannel> {
        let kind_name = match kind {
            ChannelKind::Shell => "shell",
            ChannelKind::Sftp => "SFTP",
            ChannelKind::Control => "control",
        };
        if self.inner.closed.load(Ordering::SeqCst) {
            bail!("SSH connection is closed; reconnect required");
        }
        if Instant::now() >= deadline {
            bail!("timed out opening an SSH channel");
        }
        self.wait_for_auth_slot().await?;
        log::info!(
            "SSH {}: opening another transport for {kind_name} capacity",
            self.inner.config.label(),
        );
        let connect_started = Instant::now();

        let (handle, warning) =
            match timeout_at(deadline, connect_transport(&self.inner.config)).await {
                Ok(Ok((handle, warning))) => {
                    self.record_auth_success();
                    log::debug!(
                        "SSH {}: overflow transport authenticated after {:?}",
                        self.inner.config.label(),
                        connect_started.elapsed(),
                    );
                    (handle, warning)
                }
                Ok(Err(error)) => {
                    // The server actually rejected the connect/auth attempt.
                    self.record_auth_failure();
                    log::warn!(
                        "SSH {}: overflow transport failed after {:?}: {error:#}",
                        self.inner.config.label(),
                        connect_started.elapsed(),
                    );
                    return Err(error);
                }
                Err(_) => {
                    // Caller deadline elapsed while connecting; that is not an
                    // authentication failure and must not back off the pool.
                    log::warn!(
                        "SSH {}: overflow transport timed out after {:?}",
                        self.inner.config.label(),
                        connect_started.elapsed(),
                    );
                    bail!("timed out opening another SSH connection for a new shell");
                }
            };
        if let Some(warning) = warning {
            log::warn!(
                "SSH transport {}: overflow connection warning: {warning}",
                self.inner.config.label()
            );
        }
        let link = Arc::new(SshLink::new(handle));
        if self.inner.closed.load(Ordering::SeqCst) {
            link.shutdown().await;
            bail!("SSH connection is closed; reconnect required");
        }
        let lease = link
            .acquire_on_new_link(kind)
            .context("new SSH connection did not provide a channel slot")?;
        let channel = match link.open_channel(deadline).await {
            Ok(channel) => channel,
            Err(error) => {
                drop(lease);
                link.shutdown().await;
                let detail = match channel_rejection(&error) {
                    Some(ChannelRejection::SessionLimit) => {
                        "server refused a new SSH session channel (session, process, or login limit reached)"
                    }
                    Some(ChannelRejection::ResourceShortage) => {
                        "server ran out of resources for a new SSH session channel (process, pty, or memory limit)"
                    }
                    None if is_channel_open_timeout(&error) => {
                        "server did not answer a new SSH session channel in time (possible connection, process, or login limit)"
                    }
                    None => return Err(error),
                };
                return Err(server_limit(detail));
            }
        };
        if self.inner.closed.load(Ordering::SeqCst) {
            drop(lease);
            let _ = channel.close().await;
            link.shutdown().await;
            bail!("SSH connection is closed; reconnect required");
        }
        // Publish the link and release its reservation under one lock so
        // concurrent opens never observe a transient overshoot or a false
        // transport-limit result.
        reservation.publish(link.clone());
        log::info!(
            "SSH {}: opened another transport for {kind_name} capacity after {:?}",
            self.inner.config.label(),
            connect_started.elapsed(),
        );
        Ok(OpenedSessionChannel {
            channel,
            lease,
            link,
        })
    }

    async fn wait_for_auth_slot(&self) -> anyhow::Result<()> {
        let next_attempt = self
            .inner
            .auth_backoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next_attempt;
        if next_attempt.is_some_and(|next_attempt| Instant::now() < next_attempt) {
            bail!("SSH authentication is backing off after a recent failure");
        }
        Ok(())
    }

    fn record_auth_failure(&self) {
        let mut backoff = self
            .inner
            .auth_backoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        backoff.failures = backoff.failures.saturating_add(1);
        let shift = (backoff.failures - 1).min(6);
        let delay = AUTH_BACKOFF_BASE
            .saturating_mul(1u32 << shift)
            .min(AUTH_BACKOFF_MAX);
        backoff.next_attempt = Some(Instant::now() + delay);
    }

    fn record_auth_success(&self) {
        *self
            .inner
            .auth_backoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = AuthBackoff::default();
    }

    /// Open a new interactive shell on a fresh authenticated transport.
    ///
    /// Every transport carries one single-use shell slot
    /// (`SHELLS_PER_TRANSPORT = 1`): a transport that already opened a shell
    /// is never selected for another one, even after that shell ends. Control
    /// and SFTP channels remain shared across the pool.
    pub async fn open_shell(&self, config: &SshConfig) -> anyhow::Result<SshSession> {
        self.open_shell_with_remote_ip(config, None).await
    }

    async fn open_shell_with_remote_ip(
        &self,
        config: &SshConfig,
        remote_ip: Option<String>,
    ) -> anyhow::Result<SshSession> {
        let deadline = Instant::now() + SHELL_OPEN_TIMEOUT;
        let started = Instant::now();
        let opened = self.open_plain_shell_channel(config, deadline).await?;
        let link = opened.link;
        log::info!(
            "SSH shell {}: plain shell channel ready after {:?}",
            config.label(),
            started.elapsed(),
        );
        let (terminal, peer) =
            spawn_stream(config.cols, config.rows, config.scrollback, config.label())?;
        let task_control = self.clone();
        let channel_label = config.label();
        tokio::spawn(async move {
            // The lease lives with this shell channel, so the connection's
            // channel budget remains reserved until the shell ends.
            run_channel(
                task_control,
                opened.lease,
                opened.channel,
                peer,
                channel_label,
                Vec::new(),
            )
            .await;
        });
        Ok(SshSession {
            terminal,
            control: self.clone(),
            link: ShellLink { link },
            remote_ip,
            warning: None,
        })
    }

    async fn open_plain_shell_channel(
        &self,
        config: &SshConfig,
        deadline: Instant,
    ) -> anyhow::Result<OpenedSessionChannel> {
        let OpenedSessionChannel {
            channel,
            lease,
            link,
        } = self.open_session_at(ChannelKind::Shell, deadline).await?;
        let mut channel = PendingChannel::new(channel);
        request_shell_pty(channel.channel_mut(), config, deadline).await?;
        timeout_at(
            channel_setup_deadline(deadline),
            channel.channel_mut().request_shell(true),
        )
        .await
        .map_err(|_| anyhow::anyhow!("server did not answer the shell request"))?
        .context("server rejected the shell request")?;
        link.mark_shell_used();
        Ok(OpenedSessionChannel {
            channel: channel.into_channel(),
            lease,
            link,
        })
    }

    /// Execute a one-shot remote command. Output is capped and the channel is
    /// closed on timeout so a hung command cannot block the connection.
    pub async fn exec(
        &self,
        command: &str,
        timeout: Duration,
        max_output: usize,
    ) -> anyhow::Result<ExecOutput> {
        self.exec_cancellable(command, timeout, max_output, None)
            .await
    }

    /// Execute a one-shot remote command that can be abandoned when a newer
    /// query supersedes it. Closing the channel also drops the remote process.
    pub async fn exec_cancellable(
        &self,
        command: &str,
        timeout: Duration,
        max_output: usize,
        cancel: Option<ExecCancel>,
    ) -> anyhow::Result<ExecOutput> {
        self.exec_inner(command, Some(timeout), max_output, cancel)
            .await
    }

    /// Execute a one-shot remote command without an overall deadline.
    ///
    /// Channel setup stays bounded, and the command stops when the transport
    /// fails or the `cancel` probe returns true. Use this for work whose
    /// runtime scales with the repository, such as Git commands on very large
    /// repositories: there is no fixed timeout that can kill a healthy
    /// command, while the caller can still abandon it when it is superseded.
    pub async fn exec_unbounded(
        &self,
        command: &str,
        max_output: usize,
        cancel: Option<ExecCancel>,
    ) -> anyhow::Result<ExecOutput> {
        self.exec_inner(command, None, max_output, cancel).await
    }

    async fn exec_inner(
        &self,
        command: &str,
        timeout: Option<Duration>,
        max_output: usize,
        cancel: Option<ExecCancel>,
    ) -> anyhow::Result<ExecOutput> {
        let setup_deadline = match timeout {
            Some(timeout) => Instant::now() + timeout,
            None => Instant::now() + CHANNEL_SETUP_TIMEOUT,
        };
        let run_deadline = timeout.map(|_| setup_deadline);
        let opened = tokio::select! {
            biased;
            _ = wait_cancelled(cancel.as_ref()) => {
                return Ok(ExecOutput {
                    cancelled: true,
                    ..ExecOutput::default()
                });
            }
            opened = self.open_session_at(ChannelKind::Control, setup_deadline) => opened?,
        };
        let OpenedSessionChannel { channel, lease, .. } = opened;
        // An unbounded command gets a fresh setup budget for the exec request
        // itself; otherwise a slow channel open would leave the healthy
        // command with almost no time to send its request.
        let request_deadline = match timeout {
            Some(_) => setup_deadline,
            None => Instant::now() + CHANNEL_SETUP_TIMEOUT,
        };
        Self::run_exec(
            channel,
            lease,
            command,
            request_deadline,
            run_deadline,
            max_output,
            cancel,
        )
        .await
    }

    /// Run a no-PTY exec probe on a specific transport. An anchorless
    /// single-shell pane must read the process table on its own transport so
    /// its connection's sshd root is the pane's sshd root; anchored probes
    /// read the host-wide snapshot and may use any pooled transport.
    async fn exec_on_link(
        &self,
        link: &Arc<SshLink>,
        command: &str,
        timeout: Duration,
        max_output: usize,
    ) -> anyhow::Result<ExecOutput> {
        let deadline = Instant::now() + timeout;
        loop {
            if link.is_unhealthy() || link.at_session_limit() || link.is_retiring() {
                bail!("shell transport is no longer available for process probes");
            }
            let Some(lease) = link.try_acquire(ChannelKind::Control) else {
                if Instant::now() >= deadline {
                    bail!("timed out reserving a control channel on the shell transport");
                }
                sleep(Duration::from_millis(10)).await;
                continue;
            };
            match link.open_channel(deadline).await {
                Ok(channel) => {
                    return Self::run_exec(
                        channel,
                        lease,
                        command,
                        deadline,
                        Some(deadline),
                        max_output,
                        None,
                    )
                    .await;
                }
                Err(error) => {
                    drop(lease);
                    match channel_rejection(&error) {
                        Some(ChannelRejection::SessionLimit) => {
                            link.reach_session_limit();
                            return Err(error);
                        }
                        Some(ChannelRejection::ResourceShortage) if Instant::now() < deadline => {
                            sleep(TRANSIENT_CHANNEL_RETRY_DELAY).await;
                        }
                        _ => return Err(error),
                    }
                }
            }
        }
    }

    async fn run_exec(
        mut channel: Channel<russh::client::Msg>,
        mut lease: ChannelLease,
        command: &str,
        request_deadline: Instant,
        run_deadline: Option<Instant>,
        max_output: usize,
        cancel: Option<ExecCancel>,
    ) -> anyhow::Result<ExecOutput> {
        // Keep the permit until the command and its channel are finished so
        // the idle reaper never closes a transport with a live exec on it.
        // Bound the exec request itself. A server that never answers it used
        // to leave callers (agent probes, split-cwd probes) waiting forever.
        let request = timeout_at(request_deadline, channel.exec(true, command));
        tokio::select! {
            biased;
            _ = wait_link_failed(&mut lease.link_failed) => {
                let _ = tokio::time::timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
                bail!("SSH transport became unavailable");
            }
            _ = wait_cancelled(cancel.as_ref()) => {
                let _ = tokio::time::timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
                return Ok(ExecOutput {
                    cancelled: true,
                    ..ExecOutput::default()
                });
            }
            result = request => {
                result
                    .map_err(|_| anyhow::anyhow!("timed out requesting remote exec"))?
                    .context("failed to request remote exec")?;
            }
        }
        let mut output = ExecOutput::default();
        let mut link_failed = false;
        let deadline = async move {
            match run_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                biased;
                _ = wait_link_failed(&mut lease.link_failed) => {
                    link_failed = true;
                    break;
                }
                _ = wait_cancelled(cancel.as_ref()) => {
                    output.cancelled = true;
                    break;
                }
                _ = &mut deadline => {
                    output.timed_out = true;
                    break;
                }
                message = channel.wait() => {
                    match message {
                        Some(ChannelMsg::Data { data }) => {
                            if !output.push_stdout(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                            if !output.push_stderr(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            output.exit_status = Some(exit_status);
                        }
                        Some(ChannelMsg::ExitSignal { .. }) => {}
                        Some(ChannelMsg::Failure) => {
                            output.rejected = true;
                        }
                        Some(ChannelMsg::Close) | None => break,
                        _ => {}
                    }
                }
            }
        }
        let _ = timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
        if link_failed {
            bail!("SSH transport became unavailable");
        }
        Ok(output)
    }

    /// Execute a command with a bounded stdin payload, then drain stdout/stderr.
    /// Used for `git apply -` style patches.
    pub async fn exec_with_stdin(
        &self,
        command: &str,
        input: &[u8],
        timeout: Duration,
        max_output: usize,
    ) -> anyhow::Result<ExecOutput> {
        let deadline = Instant::now() + timeout;
        let OpenedSessionChannel {
            mut channel,
            mut lease,
            ..
        } = self.open_session_at(ChannelKind::Control, deadline).await?;
        let request = timeout_at(deadline, channel.exec(true, command));
        tokio::select! {
            biased;
            _ = wait_link_failed(&mut lease.link_failed) => {
                let _ = tokio::time::timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
                bail!("SSH transport became unavailable");
            }
            result = request => {
                result
                    .map_err(|_| anyhow::anyhow!("timed out requesting remote exec"))?
                    .context("failed to request remote exec")?;
            }
        }
        // Write stdin concurrently with draining the output. Writing the whole
        // payload first deadlocks when the remote program starts emitting more
        // than one channel window before consuming its input.
        let mut writer = channel.make_writer();
        let payload = input.to_vec();
        let (write_tx, mut write_rx) = tokio::sync::oneshot::channel();
        let write_task = tokio::spawn(async move {
            let result = writer.write_all(&payload).await;
            let _ = write_tx.send(result);
        });
        let mut stdin_closed = false;
        let mut link_failed = false;
        let mut output = ExecOutput::default();
        let deadline = tokio::time::sleep_until(deadline);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                biased;
                _ = wait_link_failed(&mut lease.link_failed) => {
                    link_failed = true;
                    break;
                }
                _ = &mut deadline => {
                    output.timed_out = true;
                    break;
                }
                result = &mut write_rx, if !stdin_closed => {
                    if let Ok(Err(error)) = result {
                        write_task.abort();
                        let _ = tokio::time::timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
                        return Err(anyhow::Error::new(error)).context("failed to write remote stdin");
                    }
                    channel
                        .eof()
                        .await
                        .context("failed to close remote stdin")?;
                    stdin_closed = true;
                }
                message = channel.wait() => {
                    match message {
                        Some(ChannelMsg::Data { data }) => {
                            if !output.push_stdout(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                            if !output.push_stderr(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            output.exit_status = Some(exit_status);
                        }
                        Some(ChannelMsg::Failure) => output.rejected = true,
                        Some(ChannelMsg::Close) | None => break,
                        _ => {}
                    }
                }
            }
        }
        write_task.abort();
        let _ = tokio::time::timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
        if link_failed {
            bail!("SSH transport became unavailable");
        }
        Ok(output)
    }

    /// Attribute an agent to the pane from its anchored shell subtree.
    ///
    /// A shared connection has several login shells below one sshd, so the
    /// connection root cannot identify a pane. `Unavailable` (missing anchor,
    /// missing `ps`, timeout, truncated or unexpected tree) must leave the
    /// current badge alone.
    pub async fn probe_agent(
        &self,
        anchor: Option<&ShellAnchor>,
        registry: &[RegistryAgent],
        timeout: Duration,
        max_output: usize,
    ) -> ProcessProbe {
        self.probe_processes(anchor, registry, timeout, max_output)
            .await
            .map(|observation| ProcessProbe::Snapshot(observation.agent))
            .unwrap_or(ProcessProbe::Unavailable)
    }

    /// Best-effort version of the agent command available to this SSH login.
    ///
    /// The probe uses `sh -c` so the login shell's syntax is irrelevant. A
    /// missing `--version`, timeout, malformed output, or unavailable command
    /// returns `None`; callers then use only generic manifests.
    pub async fn probe_agent_version(
        &self,
        command: &str,
        timeout: Duration,
        max_output: usize,
    ) -> Option<String> {
        let command = command.trim();
        if command.is_empty() {
            return None;
        }
        let invocation = format!(
            "{} --version 2>/dev/null",
            quote_shell_token(command, ShellKind::Posix)
        );
        let script = format!("sh -c {}", quote_shell_token(&invocation, ShellKind::Posix));
        let output = self.exec(&script, timeout, max_output).await.ok()?;
        if output.timed_out || output.rejected || output.truncated || output.stdout.is_empty() {
            return None;
        }
        extract_agent_version(&output.stdout_text())
    }

    /// Read the pane's process tree once for both agent attribution and the
    /// close-tab guard.
    pub async fn probe_processes(
        &self,
        anchor: Option<&ShellAnchor>,
        registry: &[RegistryAgent],
        timeout: Duration,
        max_output: usize,
    ) -> Option<ProcessObservation> {
        let anchor = anchor?;
        let Ok(output) = self.exec(PS_COMMAND, timeout, max_output).await else {
            return None;
        };
        if output.timed_out || output.rejected || output.truncated || output.stdout.is_empty() {
            return None;
        }
        observe_processes_for_anchor_from_ps(
            &output.stdout_text(),
            anchor.pid,
            &anchor.started_at,
            anchor.session,
            &anchor.tty,
            registry,
        )
    }

    /// Read a pane's process tree when the shell has no PID anchor yet.
    ///
    /// Anchored probes may run on any pooled transport because `ps` reports
    /// the whole host. An anchorless probe must run on the shell's own
    /// transport: its snapshot is trustworthy only when the connection's sshd
    /// root has exactly one interactive terminal branch, which ties the
    /// connection root to this pane. A shared connection with several
    /// branches returns `None` instead of guessing.
    pub async fn probe_processes_for_shell(
        &self,
        shell: &ShellLink,
        anchor: Option<&ShellAnchor>,
        registry: &[RegistryAgent],
        timeout: Duration,
        max_output: usize,
    ) -> Option<ProcessObservation> {
        let output = match anchor {
            Some(_) => self.exec(PS_COMMAND, timeout, max_output).await,
            None => {
                self.exec_on_link(&shell.link, PS_COMMAND, timeout, max_output)
                    .await
            }
        }
        .ok()?;
        if output.timed_out || output.rejected || output.truncated || output.stdout.is_empty() {
            return None;
        }
        match anchor {
            Some(anchor) => observe_processes_for_anchor_from_ps(
                &output.stdout_text(),
                anchor.pid,
                &anchor.started_at,
                anchor.session,
                &anchor.tty,
                registry,
            ),
            None => observe_processes_for_single_shell_from_ps(&output.stdout_text(), registry),
        }
    }

    /// Current directory of the pane's interactive shell, used by a split so
    /// the new shell starts where the user is. The probe runs on an exec
    /// channel and never writes to the interactive shell.
    pub async fn probe_shell_cwd(
        &self,
        anchor: Option<&ShellAnchor>,
        timeout: Duration,
        max_output: usize,
    ) -> Option<String> {
        let anchor = anchor?;
        let output = self.exec(PS_COMMAND, timeout, max_output).await.ok()?;
        if output.timed_out || output.rejected || output.truncated || output.stdout.is_empty() {
            log::warn!(
                "remote shell cwd: process probe failed \
                 (timed_out={}, rejected={}, truncated={}, empty={})",
                output.timed_out,
                output.rejected,
                output.truncated,
                output.stdout.is_empty()
            );
            return None;
        }
        let Some(shell) = interactive_shell_for_anchor_from_ps(
            &output.stdout_text(),
            anchor.pid,
            &anchor.started_at,
            anchor.session,
            &anchor.tty,
        ) else {
            log::warn!("remote shell cwd: could not identify the pane's interactive shell");
            return None;
        };
        self.shell_cwd_for_pid(&shell, timeout, max_output).await
    }

    /// Read one known process's current directory. The caller usually already
    /// has a process snapshot (the remote agent probe exposes its interactive
    /// shell PID), so this is one extra exec instead of another full `ps`.
    pub async fn shell_cwd_for_pid(
        &self,
        shell: &ShellObservation,
        timeout: Duration,
        max_output: usize,
    ) -> Option<String> {
        let token = Uuid::new_v4().simple().to_string();
        let before = format!("\x1eCOBDECK_CWD_BEFORE:{token}:");
        let after = format!("\x1eCOBDECK_CWD_AFTER:{token}:");
        let command = validated_shell_cwd_command(shell, &before, &after);
        let output = self.exec(&command, timeout, max_output).await.ok()?;
        if output.timed_out || output.rejected || output.truncated {
            log::warn!(
                "remote shell cwd: cwd lookup for pid {} failed \
                 (timed_out={}, rejected={}, truncated={})",
                shell.pid,
                output.timed_out,
                output.rejected,
                output.truncated
            );
            return None;
        }
        let cwd =
            validated_shell_cwd_output(&output.stdout, before.as_bytes(), after.as_bytes(), shell);
        if cwd.is_none() {
            log::warn!(
                "remote shell cwd: pid {} changed identity or did not return an absolute path",
                shell.pid
            );
        }
        cwd
    }

    /// Lazily open an SFTP subsystem over one of the shared connections.
    ///
    /// `sftp_open` serializes subsystem creation. The SFTP cache lock is only
    /// taken for short checks/stores, never while acquiring `lifecycle`;
    /// shutdown acquires `lifecycle` before the SFTP cache, so the reverse
    /// order would deadlock.
    pub async fn sftp(&self) -> anyhow::Result<Arc<SftpSession>> {
        let _open = self.inner.sftp_open.lock().await;
        {
            let mut cached = self.inner.sftp.lock().await;
            if let Some((sftp, _, link)) = cached.as_ref()
                && link.is_usable()
            {
                return Ok(sftp.clone());
            }
            // A cached subsystem belongs to one transport. Replace it as soon
            // as that link is dead or unhealthy instead of handing a broken
            // session to callers.
            let _ = cached.take();
        }
        let deadline = Instant::now() + OPEN_TIMEOUT;
        let _lifecycle = self.inner.lifecycle.read().await;
        if self.inner.closed.load(Ordering::SeqCst) {
            bail!("SSH connection is closed; reconnect required");
        }
        let OpenedSessionChannel {
            channel,
            lease,
            link,
        } = self
            .open_session_at_locked(ChannelKind::Sftp, deadline)
            .await?;
        // Close the channel on any early exit (timeout, refusal, or a failed
        // handshake) so the server does not keep an unused session slot open.
        let mut channel = PendingChannel::new(channel);
        timeout_at(
            deadline,
            channel.channel_mut().request_subsystem(true, "sftp"),
        )
        .await
        .map_err(|_| anyhow::anyhow!("timed out requesting the SFTP subsystem"))?
        .context("failed to request the SFTP subsystem")?;
        timeout_at(deadline, async {
            loop {
                match channel.channel_mut().wait().await {
                    Some(ChannelMsg::Success) => return Ok::<(), anyhow::Error>(()),
                    Some(ChannelMsg::Failure) => bail!("server refused the SFTP subsystem"),
                    Some(ChannelMsg::Close) | None => bail!("channel closed during SFTP handshake"),
                    _ => {}
                }
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for the SFTP subsystem"))??;
        // Bounded by the same deadline: a server that never answers INIT must
        // not block every later `sftp()` call on this connection.
        let sftp = timeout_at(
            deadline,
            SftpSession::new(channel.into_channel().into_stream()),
        )
        .await
        .map_err(|_| anyhow::anyhow!("timed out initializing SFTP"))?
        .context("failed to initialize SFTP")?;
        sftp.set_timeout(30);
        let sftp = Arc::new(sftp);
        if self.inner.closed.load(Ordering::SeqCst) {
            bail!("SSH connection is closed; reconnect required");
        }
        if !link.is_usable() {
            bail!("SSH transport became unhealthy while opening SFTP");
        }
        // Fail the subsystem promptly when its transport is marked unhealthy;
        // the next `sftp()` call will build a new one on a healthy link.
        let mut link_failed = lease.link_failed.clone();
        let watched_sftp = sftp.clone();
        tokio::spawn(async move {
            wait_link_failed(&mut link_failed).await;
            let _ = watched_sftp.close().await;
        });
        // Lock order here is lifecycle(read) -> sftp, matching shutdown's
        // lifecycle(write) -> sftp.
        let mut cached = self.inner.sftp.lock().await;
        *cached = Some((sftp.clone(), lease, link));
        Ok(sftp)
    }

    /// Open a long-lived bidirectional exec channel with no PTY.
    ///
    /// The returned [`ExecStream`] carries the remote process's stdin/stdout
    /// as raw bytes; remote stderr is drained and discarded. `timeout` bounds
    /// opening the channel and sending the exec request, not the lifetime of
    /// the stream. Dropping the stream closes the channel.
    pub async fn open_exec_stream(
        &self,
        command: &str,
        timeout: Duration,
    ) -> anyhow::Result<ExecStream> {
        let deadline = Instant::now() + timeout;
        let OpenedSessionChannel {
            channel, mut lease, ..
        } = self.open_session_at(ChannelKind::Control, deadline).await?;
        let request = timeout_at(deadline, channel.exec(true, command));
        tokio::select! {
            biased;
            _ = wait_link_failed(&mut lease.link_failed) => {
                let _ = tokio::time::timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
                bail!("SSH transport became unavailable");
            }
            result = request => {
                result
                    .map_err(|_| anyhow::anyhow!("timed out requesting remote exec"))?
                    .context("failed to request remote exec")?;
            }
        }
        Ok(ExecStream {
            stream: Some(channel.into_stream()),
            runtime: tokio::runtime::Handle::current(),
            lease,
        })
    }

    /// Disconnect every pooled transport and drop the cached SFTP subsystem.
    /// Cloning `SshControl` after this opens nothing: `open_session_at` reports
    /// that the connection is closed.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let _lifecycle = self.inner.lifecycle.write().await;
        // Release the cached channel before closing its transport so the
        // server observes a clean teardown.
        let _ = self.inner.sftp.lock().await.take();
        let links = {
            let mut pool = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut pool.links)
        };
        for link in links {
            let _ = timeout(LINK_SHUTDOWN_TIMEOUT, link.shutdown()).await;
        }
    }
}

/// Close idle transports that already consumed their single-use shell slot.
/// Opening a new shell after the user closed an old pane calls this first so
/// a server at its connection/login limit can accept the replacement promptly
/// instead of waiting for the periodic idle sweep. Retiring the last idle
/// shell transport as well lets a server limited to a single login accept the
/// replacement; if the replacement connection then fails, the pool reports
/// `Down` and the normal host reconnect path recovers it.
async fn reap_idle_shell_transports(inner: &Arc<ControlInner>) {
    if inner.closed.load(Ordering::SeqCst) {
        return;
    }
    let mut retire = Vec::new();
    {
        let mut pool = inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut keep = Vec::with_capacity(pool.links.len());
        for link in pool.links.drain(..) {
            let is_candidate = link.shell_used.load(Ordering::SeqCst)
                && link.budget.total.available_permits() == TOTAL_CHANNEL_BUDGET;
            if is_candidate {
                let mut state = link
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !state.retiring && !link.is_unhealthy() && link.is_alive_now() {
                    state.retiring = true;
                    drop(state);
                    retire.push(link);
                    continue;
                }
            }
            keep.push(link);
        }
        pool.links = keep;
    }
    for link in retire {
        log::debug!("retiring an idle single-use shell transport before opening a new shell");
        let _ = timeout(LINK_SHUTDOWN_TIMEOUT, link.shutdown()).await;
    }
}

/// Long-lived bidirectional exec channel used to carry a framed protocol such
/// as `cobdeck-server --stdio` over an SSH exec request.
///
/// Holding the stream keeps the channel's budget slot reserved and ties its
/// lifetime to the pooled transport: when the transport fails, reads and
/// writes return an I/O error instead of waiting forever.
pub struct ExecStream {
    stream: Option<russh::ChannelStream<russh::client::Msg>>,
    runtime: tokio::runtime::Handle,
    lease: ChannelLease,
}

impl Drop for ExecStream {
    fn drop(&mut self) {
        // russh's ChannelCloseOnDrop spawns a close task. The last client
        // reference can be released by a UI thread, outside Tokio entirely.
        let _entered = self.runtime.enter();
        drop(self.stream.take());
    }
}

impl ExecStream {
    fn link_lost(&self) -> Option<io::Error> {
        if *self.lease.link_failed.borrow() {
            Some(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "SSH transport became unavailable",
            ))
        } else {
            None
        }
    }
}

impl AsyncRead for ExecStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(error) = self.link_lost() {
            return Poll::Ready(Err(error));
        }
        Pin::new(self.stream.as_mut().expect("live exec stream")).poll_read(cx, buf)
    }
}

impl AsyncWrite for ExecStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(error) = self.link_lost() {
            return Poll::Ready(Err(error));
        }
        Pin::new(self.stream.as_mut().expect("live exec stream")).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(error) = self.link_lost() {
            return Poll::Ready(Err(error));
        }
        Pin::new(self.stream.as_mut().expect("live exec stream")).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.stream.as_mut().expect("live exec stream")).poll_shutdown(cx)
    }
}

/// Close transports that have no open channels. The last usable transport is
/// always kept; unhealthy transports are retired once idle, and dead handles
/// are retired at once.
async fn reap_idle_transports(inner: &Arc<ControlInner>, idle_for: Duration) {
    if inner.closed.load(Ordering::SeqCst) {
        return;
    }
    let links = {
        let pool = inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.links.clone()
    };
    if links.is_empty() {
        return;
    }
    let healthy_alive = links
        .iter()
        .filter(|link| !link.is_unhealthy() && !link.is_retiring() && link.is_alive_now())
        .count();
    let now = std::time::Instant::now();
    let mut healthy_remaining = healthy_alive;
    let mut retire = Vec::new();
    for link in &links {
        let mut state = link
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.retiring {
            continue;
        }
        let alive = link.is_alive_now();
        let idle = link.budget.total.available_permits() == TOTAL_CHANNEL_BUDGET;
        if !alive {
            state.retiring = true;
            retire.push(link.clone());
            continue;
        }
        if link.is_unhealthy() {
            // Keep the last unhealthy link: with no healthy transport left the
            // pool must still have a link so a new shell can grow it instead of
            // seeing an empty pool reported as closed. It is retired once a
            // healthy replacement exists.
            if idle && healthy_remaining > 0 {
                state.retiring = true;
                retire.push(link.clone());
            } else {
                state.idle_since = None;
            }
            continue;
        }
        if !idle {
            state.idle_since = None;
            continue;
        }
        if healthy_remaining <= 1 {
            state.idle_since = None;
            continue;
        }
        match state.idle_since {
            None => state.idle_since = Some(now),
            Some(since) if now.duration_since(since) >= idle_for => {
                state.retiring = true;
                healthy_remaining -= 1;
                retire.push(link.clone());
            }
            Some(_) => {}
        }
    }
    if retire.is_empty() {
        return;
    }
    {
        let mut pool = inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.links
            .retain(|candidate| !retire.iter().any(|retired| Arc::ptr_eq(candidate, retired)));
    }
    for link in retire {
        log::debug!("retiring an idle SSH transport");
        let _ = timeout(LINK_SHUTDOWN_TIMEOUT, link.shutdown()).await;
    }
}

fn channel_rejection(error: &anyhow::Error) -> Option<ChannelRejection> {
    error
        .chain()
        .find_map(|cause| match cause.downcast_ref::<russh::Error>() {
            Some(russh::Error::ChannelOpenFailure(
                russh::ChannelOpenFailure::AdministrativelyProhibited
                | russh::ChannelOpenFailure::ConnectFailed,
            )) => Some(ChannelRejection::SessionLimit),
            Some(russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::ResourceShortage)) => {
                Some(ChannelRejection::ResourceShortage)
            }
            _ => None,
        })
}

fn channel_setup_deadline(overall: Instant) -> Instant {
    overall.min(Instant::now() + CHANNEL_SETUP_TIMEOUT)
}

async fn request_shell_pty(
    channel: &Channel<russh::client::Msg>,
    config: &SshConfig,
    deadline: Instant,
) -> anyhow::Result<()> {
    timeout_at(
        channel_setup_deadline(deadline),
        channel.request_pty(
            true,
            "xterm-256color",
            config.cols.max(2) as u32,
            config.rows.max(1) as u32,
            0,
            0,
            &[],
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("server did not answer the PTY request"))?
    .context("server rejected the PTY request")
}

fn shell_identity_script(pid: &str) -> String {
    format!(
        "identity=$(LC_ALL=C ps -o lstart=,sid=,tty= -p {pid} 2>/dev/null || \
         LC_ALL=C ps -p {pid} -o lstart=,sid=,tty= 2>/dev/null); \
         [ -n \"$identity\" ] || identity=$(LC_ALL=C ps -o lstart=,sess=,tty= -p {pid} 2>/dev/null || \
         LC_ALL=C ps -p {pid} -o lstart=,sess=,tty= 2>/dev/null); \
         printf '%s' \"$identity\""
    )
}

fn shell_identity_assignment_script(pid: &str) -> String {
    let identity = shell_identity_script(pid);
    format!(
        "identity=$({identity}); set -- $identity; \
         start=\"$1 $2 $3 $4 $5\"; session=\"$6\"; tty=\"$7\""
    )
}

fn shell_identity_marker_script(pid: u32, marker_start: &str) -> String {
    let pid = pid.to_string();
    let identity = shell_identity_assignment_script(&pid);
    let marker = marker_start.trim_start_matches('\x1e');
    format!(
        "{identity}; \
         printf \"\\036{marker}%s\\t%s\\t%s\\037\" \"$start\" \"$session\" \"$tty\""
    )
}

fn validated_shell_cwd_command(shell: &ShellObservation, before: &str, after: &str) -> String {
    let before = shell_identity_marker_script(shell.pid, before);
    let after = shell_identity_marker_script(shell.pid, after);
    let cwd = format!(
        "readlink /proc/{}/cwd 2>/dev/null || \
         lsof -a -p {} -d cwd -Fn 2>/dev/null || \
         pwdx {} 2>/dev/null",
        shell.pid, shell.pid, shell.pid
    );
    let script = format!("{before}; {cwd}; {after}");
    format!("sh -c {}", quote_shell_token(&script, ShellKind::Posix))
}

fn validated_shell_cwd_output(
    output: &[u8],
    before: &[u8],
    after: &[u8],
    shell: &ShellObservation,
) -> Option<String> {
    let before = marker_span(output, before, 0)?;
    let before_identity = std::str::from_utf8(&output[before.1..before.2]).ok()?;
    if !shell_identity_matches(before_identity, shell) {
        return None;
    }
    let after = marker_span(output, after, before.3)?;
    let after_identity = std::str::from_utf8(&output[after.1..after.2]).ok()?;
    if !shell_identity_matches(after_identity, shell) {
        return None;
    }
    parse_shell_cwd_output(&String::from_utf8_lossy(&output[before.3..after.0]))
}

/// `(marker start, value start, value end, bytes after marker)`.
fn marker_span(output: &[u8], marker: &[u8], from: usize) -> Option<(usize, usize, usize, usize)> {
    let start = from
        + output[from..]
            .windows(marker.len())
            .position(|window| window == marker)?;
    let value_start = start + marker.len();
    let value_end = value_start
        + output[value_start..]
            .iter()
            .position(|byte| *byte == b'\x1f')?;
    Some((start, value_start, value_end, value_end + 1))
}

fn shell_identity_matches(value: &str, shell: &ShellObservation) -> bool {
    let mut parts = value.split('\t');
    let (Some(started_at), Some(session), Some(tty), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    normalize_shell_identity(started_at).as_deref() == Some(shell.started_at.as_str())
        && session.trim().parse::<u32>().ok() == Some(shell.session)
        && normalize_shell_identity(tty).as_deref() == Some(shell.tty.as_str())
}

fn normalize_shell_identity(value: &str) -> Option<String> {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    (!normalized.is_empty()).then_some(normalized)
}

/// Polled cancellation probe for remote commands that a newer query replaced.
pub type ExecCancel = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Resolves when the caller cancels, or never when no probe was supplied.
async fn wait_cancelled(cancel: Option<&ExecCancel>) {
    let Some(cancel) = cancel else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        if cancel() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[derive(Default, Clone, Debug)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_status: Option<u32>,
    pub timed_out: bool,
    pub truncated: bool,
    pub rejected: bool,
    pub cancelled: bool,
}

impl ExecOutput {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }

    fn push_stdout(&mut self, data: &[u8], max: usize) -> bool {
        if self.stdout.len() >= max {
            return false;
        }
        let take = data.len().min(max - self.stdout.len());
        self.stdout.extend_from_slice(&data[..take]);
        take == data.len()
    }

    fn push_stderr(&mut self, data: &[u8], max: usize) -> bool {
        if self.stderr.len() >= max {
            return false;
        }
        let take = data.len().min(max - self.stderr.len());
        self.stderr.extend_from_slice(&data[..take]);
        take == data.len()
    }
}

/// Connect and start a shell. This keeps the old convenience signature; the
/// control handle lives inside the channel task for the terminal's lifetime.
pub async fn connect(config: SshConfig) -> anyhow::Result<SessionHandle> {
    Ok(connect_session(config).await?.terminal)
}

/// Connect and return both the terminal and the shared control channel.
pub async fn connect_session(config: SshConfig) -> anyhow::Result<SshSession> {
    let SshConnection {
        control,
        remote_ip,
        warning,
    } = connect_control(config.clone()).await?;
    let mut shell = control
        .open_shell_with_remote_ip(&config, remote_ip)
        .await?;
    shell.warning = warning;
    Ok(shell)
}

pub struct SshConnection {
    pub control: SshControl,
    pub remote_ip: Option<String>,
    pub warning: Option<String>,
}

/// Authenticate without requesting a PTY or starting a shell.
pub async fn connect_control(config: SshConfig) -> anyhow::Result<SshConnection> {
    let remote_ip = resolve_remote_ip(&config.host, config.port).await;
    let (session, warning) = connect_transport(&config).await?;
    let control = SshControl::new(config.clone(), session);
    Ok(SshConnection {
        control,
        remote_ip,
        warning,
    })
}

/// Open and authenticate one transport. The first transport is used by
/// `connect_session`; the control pool calls this again when existing
/// transports have no shell channel capacity left.
async fn connect_transport(
    config: &SshConfig,
) -> anyhow::Result<(Handle<ClientHandler>, Option<String>)> {
    let home = dirs::home_dir().context("cannot locate home directory")?;
    let known_hosts_paths = match config.known_hosts_path.clone() {
        // An explicit override (tests / portable installs) is authoritative.
        Some(path) => vec![path],
        None => {
            let mut paths = vec![home.join(".ssh").join("known_hosts")];
            if let Some(fallback) = config.known_hosts_fallback_path.clone()
                && !paths.contains(&fallback)
            {
                paths.push(fallback);
            }
            paths
        }
    };
    let error = Arc::new(Mutex::new(None));
    let warning = Arc::new(Mutex::new(None));

    let handler = ClientHandler {
        host: config.host.clone(),
        port: config.port,
        known_hosts_paths,
        accept_unknown: config.accept_unknown_host_key,
        error: error.clone(),
        warning: warning.clone(),
    };
    let ssh_config = Arc::new(client::Config {
        // The app decides this (settings: 0 = never). A silent link with a
        // live server is harmless; a dead one is caught by the keepalive
        // below, so the idle timeout only exists as a configurable safety net.
        inactivity_timeout: config.inactivity_timeout,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    });

    let mut session = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client::connect(ssh_config, (config.host.as_str(), config.port), handler),
    )
    .await
    .map_err(|_| anyhow::anyhow!("ssh connect timed out after {}s", CONNECT_TIMEOUT.as_secs()))?
    .map_err(|connect_error| {
        let detail = error.try_lock().ok().and_then(|guard| guard.clone());
        match detail {
            Some(detail) => anyhow::anyhow!(detail),
            None => anyhow::anyhow!("ssh connect failed: {connect_error}"),
        }
    })?;

    tokio::time::timeout(AUTH_TIMEOUT, authenticate(&mut session, config))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "ssh authentication timed out after {}s",
                AUTH_TIMEOUT.as_secs()
            )
        })
        .and_then(|result| result)
        .context(AuthenticationFailed)?;
    let warning = warning.lock().await.clone();
    Ok((session, warning))
}

/// Best-effort peer address for the UI. The transport still connects with the
/// configured hostname so DNS failover and `known_hosts` checking keep their
/// usual semantics; this value is metadata only.
async fn resolve_remote_ip(host: &str, port: u16) -> Option<String> {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .ok()?
    .ok()?
    .next()
    .map(|address| address.ip().to_string())
}

#[derive(Debug)]
pub struct AuthenticationFailed;

impl fmt::Display for AuthenticationFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SSH authentication failed")
    }
}

async fn authenticate(
    session: &mut Handle<ClientHandler>,
    config: &SshConfig,
) -> anyhow::Result<()> {
    match &config.auth {
        SshAuth::Password(password) => {
            let result = session
                .authenticate_password(&config.user, password.as_str())
                .await
                .context("password authentication failed")?;
            if !result.success() {
                // PAM-backed servers commonly advertise keyboard-interactive
                // instead of the plain password method. The same secret is the
                // only input this flow can supply without another UI round.
                match keyboard_interactive(session, &config.user, password.as_str()).await {
                    Ok(true) => return Ok(()),
                    _ => bail!("Authentication failed for {}@{}", config.user, config.host),
                }
            }
        }
        SshAuth::Key { path, passphrase } => {
            let key = load_secret_key(path, passphrase.as_deref())
                .with_context(|| format!("failed to load SSH key {}", path.display()))?;
            let hash = session
                .best_supported_rsa_hash()
                .await
                .context("failed to query RSA hash support")?
                .flatten();
            let result = session
                .authenticate_publickey(
                    &config.user,
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await
                .context("public key authentication failed")?;
            if !result.success() {
                bail!(
                    "Public key authentication failed for {}@{}",
                    config.user,
                    config.host
                );
            }
        }
    }
    Ok(())
}

/// Respond to keyboard-interactive prompts with `password`. Servers that ask
/// for a one-time code still need a dedicated prompt UI; this covers the much
/// more common PAM password flow.
async fn keyboard_interactive(
    session: &mut Handle<ClientHandler>,
    user: &str,
    password: &str,
) -> anyhow::Result<bool> {
    use russh::client::KeyboardInteractiveAuthResponse as Response;
    let mut response = session
        .authenticate_keyboard_interactive_start(user, None::<String>)
        .await
        .context("keyboard-interactive authentication failed")?;
    // A server may send several info requests; cap the exchange so a broken
    // peer cannot loop forever.
    for _ in 0..8 {
        match response {
            Response::Success => return Ok(true),
            Response::Failure { .. } => return Ok(false),
            Response::InfoRequest { prompts, .. } => {
                let replies = prompts
                    .iter()
                    .map(|_| password.to_string())
                    .collect::<Vec<_>>();
                response = session
                    .authenticate_keyboard_interactive_respond(replies)
                    .await
                    .context("keyboard-interactive response failed")?;
            }
        }
    }
    Ok(false)
}

async fn wait_link_failed(failed: &mut watch::Receiver<bool>) {
    loop {
        if *failed.borrow() {
            return;
        }
        if failed.changed().await.is_err() {
            // The link was dropped (for example, retired by the idle reaper).
            return;
        }
    }
}

enum ShellReadEvent {
    Data(Vec<u8>),
    ExitStatus(u32),
    ExitSignal,
    Closed,
}

enum ShellReaderEnd {
    Terminal,
    Overflow,
}

enum ShellFeederEnd {
    Delivered,
    InputClosed,
}

/// Drain one shell channel without ever waiting on its consumer. russh's
/// transport loop blocks on a bounded per-channel queue, so a terminal that
/// stops consuming output must not stop this reader from calling `wait()`.
async fn relay_shell_read(
    mut read_half: ChannelReadHalf,
    events: mpsc::UnboundedSender<ShellReadEvent>,
    backlog: Arc<AtomicUsize>,
) -> ShellReaderEnd {
    loop {
        match read_half.wait().await {
            Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                let len = data.len();
                if len == 0 {
                    continue;
                }
                let previous = backlog.fetch_add(len, Ordering::SeqCst);
                if previous.saturating_add(len) > SHELL_OUTPUT_BACKLOG_LIMIT {
                    backlog.fetch_sub(len, Ordering::SeqCst);
                    return ShellReaderEnd::Overflow;
                }
                if events.send(ShellReadEvent::Data(data.to_vec())).is_err() {
                    return ShellReaderEnd::Terminal;
                }
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                let _ = events.send(ShellReadEvent::ExitStatus(exit_status));
                return ShellReaderEnd::Terminal;
            }
            Some(ChannelMsg::ExitSignal { .. }) => {
                let _ = events.send(ShellReadEvent::ExitSignal);
                return ShellReaderEnd::Terminal;
            }
            Some(ChannelMsg::Close) | None => {
                let _ = events.send(ShellReadEvent::Closed);
                return ShellReaderEnd::Terminal;
            }
            Some(ChannelMsg::Eof) => {}
            _ => {}
        }
    }
}

async fn feed_shell_events(
    mut events: mpsc::UnboundedReceiver<ShellReadEvent>,
    feed: cob_session::FeedSender,
    initial_output: Vec<u8>,
    label: String,
    backlog: Arc<AtomicUsize>,
) -> ShellFeederEnd {
    let mut received_output = false;
    if !initial_output.is_empty() {
        feed.send(cob_session::Feed::Bytes(initial_output)).await;
    }
    while let Some(event) = events.recv().await {
        match event {
            ShellReadEvent::Data(data) => {
                let len = data.len();
                if !received_output {
                    received_output = true;
                    log::info!("SSH shell {label}: first output arrived ({} bytes)", len);
                }
                feed.send(cob_session::Feed::Bytes(data)).await;
                backlog.fetch_sub(len, Ordering::SeqCst);
            }
            ShellReadEvent::ExitStatus(exit_status) => {
                log::info!("SSH shell {label}: exit status {exit_status}");
                feed.send(cob_session::Feed::Exit(Some(exit_status as i32)))
                    .await;
                // The actor holds the exit until EOF so any data already
                // queued behind it is parsed into the final frame instead of
                // being dropped.
                feed.send(cob_session::Feed::Eof).await;
                return ShellFeederEnd::Delivered;
            }
            ShellReadEvent::ExitSignal => {
                log::warn!("SSH shell {label}: exit signal received");
                feed.send(cob_session::Feed::Exit(None)).await;
                feed.send(cob_session::Feed::Eof).await;
                return ShellFeederEnd::Delivered;
            }
            ShellReadEvent::Closed => {
                log::warn!("SSH shell {label}: channel closed");
                feed.send(cob_session::Feed::Exit(None)).await;
                feed.send(cob_session::Feed::Eof).await;
                return ShellFeederEnd::Delivered;
            }
        }
    }
    // The reader ended without a terminal event. Link failure and backlog
    // overflow are reported by the owner after it aborts this feeder.
    ShellFeederEnd::InputClosed
}

async fn run_channel(
    _control: SshControl,
    mut lease: ChannelLease,
    channel: Channel<russh::client::Msg>,
    mut peer: cob_session::StreamPeer,
    label: String,
    initial_output: Vec<u8>,
) {
    let feed = peer.feed_handle();
    let (read_half, write_half): (ChannelReadHalf, ChannelWriteHalf<russh::client::Msg>) =
        channel.split();
    let backlog = Arc::new(AtomicUsize::new(0));
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let mut reader = tokio::spawn(relay_shell_read(read_half, event_tx, backlog.clone()));
    let mut feeder = tokio::spawn(feed_shell_events(
        event_rx,
        feed.clone(),
        initial_output,
        label.clone(),
        backlog,
    ));
    let mut failure = None;

    loop {
        tokio::select! {
            biased;
            _ = wait_link_failed(&mut lease.link_failed) => {
                log::warn!("SSH shell {label}: transport became unhealthy; failing channel");
                failure = Some("SSH connection became unavailable".to_string());
                break;
            }
            command = peer.commands.recv() => {
                let Some(command) = command else {
                    break;
                };
                match command {
                    cob_session::StreamCommand::Write(bytes) => {
                        let result = tokio::select! {
                            biased;
                            _ = wait_link_failed(&mut lease.link_failed) => None,
                            result = write_half.data_bytes(bytes) => Some(result),
                        };
                        match result {
                            Some(Ok(())) => {}
                            Some(Err(error)) => {
                                log::warn!("SSH shell {label}: write failed: {error}");
                                failure = Some(format!("ssh write failed: {error}"));
                                break;
                            }
                            None => {
                                failure = Some("SSH connection became unavailable".to_string());
                                break;
                            }
                        }
                    }
                    cob_session::StreamCommand::Resize(cols, rows) => {
                        let result = tokio::select! {
                            biased;
                            _ = wait_link_failed(&mut lease.link_failed) => None,
                            result = write_half.window_change(
                                cols.max(2) as u32,
                                rows.max(1) as u32,
                                0,
                                0,
                            ) => Some(result),
                        };
                        match result {
                            Some(Ok(())) => {}
                            Some(Err(error)) => {
                                log::warn!("SSH shell {label}: resize failed: {error}");
                                failure = Some(format!("ssh resize failed: {error}"));
                                break;
                            }
                            None => {
                                failure = Some("SSH connection became unavailable".to_string());
                                break;
                            }
                        }
                    }
                    cob_session::StreamCommand::Close => break,
                }
            }
            result = &mut reader => {
                match result {
                    Ok(ShellReaderEnd::Terminal) => {
                        let drain = timeout(SHELL_FEED_DRAIN_TIMEOUT, &mut feeder);
                        tokio::pin!(drain);
                        tokio::select! {
                            biased;
                            _ = wait_link_failed(&mut lease.link_failed) => {
                                failure = Some("SSH connection became unavailable".to_string());
                            }
                            result = &mut drain => {
                                if !matches!(result, Ok(Ok(ShellFeederEnd::Delivered))) {
                                    log::warn!(
                                        "SSH shell {label}: output drain ended before the terminal received its exit"
                                    );
                                    failure = Some(
                                        "SSH terminal output could not be delivered".to_string(),
                                    );
                                }
                            }
                        }
                        break;
                    }
                    Ok(ShellReaderEnd::Overflow) => {
                        log::warn!(
                            "SSH shell {label}: output backlog exceeded {} bytes; failing stalled channel",
                            SHELL_OUTPUT_BACKLOG_LIMIT
                        );
                        failure =
                            Some("SSH output backlog exceeded; closing stalled terminal".to_string());
                        break;
                    }
                    Err(error) => {
                        log::warn!("SSH shell {label}: channel relay failed: {error}");
                        failure = Some("SSH channel relay failed".to_string());
                        break;
                    }
                }
            }
            result = &mut feeder => {
                if !matches!(result, Ok(ShellFeederEnd::Delivered)) {
                    log::warn!("SSH shell {label}: output feeder ended unexpectedly");
                    failure = Some("SSH channel relay failed".to_string());
                }
                break;
            }
        }
    }

    reader.abort();
    feeder.abort();
    let _ = timeout(CHANNEL_CLOSE_TIMEOUT, write_half.close()).await;
    if let Some(message) = failure {
        tokio::spawn(async move {
            feed.send(cob_session::Feed::Error(message)).await;
            feed.send(cob_session::Feed::Eof).await;
        });
    }
}

/// Accept `readlink` (plain path), `lsof -Fn` (`n/path`) and `pwdx`
/// (`1234: /path`). Anything else is ignored.
fn parse_shell_cwd_output(output: &str) -> Option<String> {
    for line in output.lines() {
        let line = line.trim();
        let candidate = if let Some(rest) = line.strip_prefix('n') {
            rest
        } else if let Some((pid, rest)) = line.split_once(": ")
            && pid.chars().all(|c| c.is_ascii_digit())
        {
            rest
        } else {
            line
        };
        if candidate.starts_with('/') && !candidate.contains('\0') {
            return Some(candidate.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_cwd_accepts_readlink_lsof_and_pwdx() {
        assert_eq!(
            parse_shell_cwd_output("/home/me/project\n"),
            Some("/home/me/project".into())
        );
        assert_eq!(
            parse_shell_cwd_output("p1234\nn/srv/app\n"),
            Some("/srv/app".into())
        );
        assert_eq!(
            parse_shell_cwd_output("1234: /home/me\n"),
            Some("/home/me".into())
        );
        assert_eq!(parse_shell_cwd_output("not a path\n"), None);
    }

    #[test]
    fn shell_cwd_requires_matching_identity_before_and_after_read() {
        let shell = ShellObservation {
            pid: 4321,
            name: "bash".to_string(),
            started_at: "Sun Dec 14 14:02:17 2026".to_string(),
            session: 4321,
            tty: "pts/1".to_string(),
        };
        let before = b"\x1eCOBDECK_CWD_BEFORE:token:";
        let after = b"\x1eCOBDECK_CWD_AFTER:token:";
        let stable = b"\x1eCOBDECK_CWD_BEFORE:token:Sun Dec 14 14:02:17 2026\t4321\tpts/1\x1f/home/me\n\x1eCOBDECK_CWD_AFTER:token:Sun Dec 14 14:02:17 2026\t4321\tpts/1\x1f";
        assert_eq!(
            validated_shell_cwd_output(stable, before, after, &shell).as_deref(),
            Some("/home/me")
        );

        let changed = b"\x1eCOBDECK_CWD_BEFORE:token:Sun Dec 14 14:02:17 2026\t4321\tpts/1\x1f/home/me\n\x1eCOBDECK_CWD_AFTER:token:Sun Dec 14 14:02:18 2026\t4321\tpts/1\x1f";
        assert!(validated_shell_cwd_output(changed, before, after, &shell).is_none());
    }

    #[test]
    fn shell_identity_query_falls_back_from_sid_to_sess() {
        let script = shell_identity_script("4321");
        let sid = script.find("lstart=,sid=,tty=").expect("sid query");
        let sess = script.find("lstart=,sess=,tty=").expect("sess fallback");
        assert!(sid < sess, "sid must be attempted before sess");
    }

    #[test]
    fn label_format() {
        let mut config = SshConfig {
            host: "example.com".into(),
            port: 22,
            user: "dev".into(),
            auth: SshAuth::Password("x".into()),
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: false,
            known_hosts_path: None,
            known_hosts_fallback_path: None,
            inactivity_timeout: None,
            max_transports: DEFAULT_MAX_TRANSPORTS,
            idle_transport_timeout: DEFAULT_IDLE_TRANSPORT_TIMEOUT,
        };
        assert_eq!(config.label(), "dev@example.com");
        let debug = format!("{config:?}");
        assert!(!debug.contains("x\""));
        assert!(debug.contains("Password(***)"));

        // The same account on a non-default port is a different target.
        config.port = 2222;
        assert_eq!(config.label(), "dev@example.com:2222");
    }

    #[test]
    fn output_caps() {
        let mut output = ExecOutput::default();
        assert!(!output.push_stdout(b"hello", 3));
        assert_eq!(output.stdout.len(), 3);
        assert!(!output.push_stdout(b"more", 3));
    }

    fn lease_watch() -> watch::Receiver<bool> {
        watch::channel(false).1
    }

    #[test]
    fn channel_budget_allows_one_shell_per_transport() {
        let budget = ChannelBudget::new();
        let mut leases = Vec::new();
        for _ in 0..SHELLS_PER_TRANSPORT {
            leases.push(
                budget
                    .try_acquire(ChannelKind::Shell, lease_watch())
                    .expect("shell slot"),
            );
        }

        assert!(
            budget
                .try_acquire(ChannelKind::Shell, lease_watch())
                .is_none(),
            "a transport must reject a second interactive shell"
        );
        assert!(
            budget
                .try_acquire(ChannelKind::Control, lease_watch())
                .is_some(),
            "capping shells must leave control capacity available"
        );
        drop(leases);
    }

    #[test]
    fn channel_budget_reserves_control_capacity_under_long_lived_load() {
        let shell_slots = SHELLS_PER_TRANSPORT;
        let budget = ChannelBudget::new();
        let mut leases = Vec::new();
        for _ in 0..shell_slots {
            leases.push(
                budget
                    .try_acquire(ChannelKind::Shell, lease_watch())
                    .expect("shell slot"),
            );
        }
        leases.push(
            budget
                .try_acquire(ChannelKind::Sftp, lease_watch())
                .expect("SFTP slot"),
        );
        for _ in 0..RESERVED_CONTROL_CHANNELS {
            leases.push(
                budget
                    .try_acquire(ChannelKind::Control, lease_watch())
                    .expect("reserved control slot"),
            );
        }

        assert!(
            budget
                .try_acquire(ChannelKind::Shell, lease_watch())
                .is_none(),
            "the shell cap must reject a shell beyond the available budget"
        );
        for _ in 0..(TOTAL_CHANNEL_BUDGET - shell_slots - SFTP_CHANNEL_BUDGET - 1) {
            leases.push(
                budget
                    .try_acquire(ChannelKind::Control, lease_watch())
                    .expect("remaining control capacity"),
            );
        }
        assert_eq!(budget.total.available_permits(), 0);
        assert!(
            budget
                .try_acquire(ChannelKind::Control, lease_watch())
                .is_none(),
            "the total cap must bound control traffic"
        );

        leases.pop();
        let _control = budget
            .try_acquire(ChannelKind::Control, lease_watch())
            .expect("released control capacity becomes available");
    }

    #[test]
    fn shell_capacity_requires_both_the_shell_and_total_budget() {
        let budget = ChannelBudget::new();
        let mut leases = vec![
            budget
                .try_acquire(ChannelKind::Sftp, lease_watch())
                .expect("SFTP slot"),
        ];
        for _ in 0..(TOTAL_CHANNEL_BUDGET - SFTP_CHANNEL_BUDGET) {
            leases.push(
                budget
                    .try_acquire(ChannelKind::Control, lease_watch())
                    .expect("control slot"),
            );
        }

        assert_eq!(budget.shells.available_permits(), SHELLS_PER_TRANSPORT);
        assert_eq!(budget.total.available_permits(), 0);
        assert!(!budget.has_capacity(ChannelKind::Shell));
        assert!(budget.has_category_capacity(ChannelKind::Shell));
        assert!(
            budget
                .try_acquire(ChannelKind::Shell, lease_watch())
                .is_none()
        );

        leases.pop();
        assert!(budget.has_capacity(ChannelKind::Shell));
    }

    #[test]
    fn server_rejections_distinguish_session_limits_from_shortages() {
        let capacity = anyhow::Error::new(russh::Error::ChannelOpenFailure(
            russh::ChannelOpenFailure::AdministrativelyProhibited,
        ));
        assert_eq!(
            channel_rejection(&capacity),
            Some(ChannelRejection::SessionLimit)
        );

        // Some servers report a per-connection session limit as ConnectFailed
        // instead of AdministrativelyProhibited. Treat it the same way so the
        // pool can fall back to another healthy transport or grow a new one.
        let refused = anyhow::Error::new(russh::Error::ChannelOpenFailure(
            russh::ChannelOpenFailure::ConnectFailed,
        ));
        assert_eq!(
            channel_rejection(&refused),
            Some(ChannelRejection::SessionLimit)
        );

        let shortage = anyhow::Error::new(russh::Error::ChannelOpenFailure(
            russh::ChannelOpenFailure::ResourceShortage,
        ));
        assert_eq!(
            channel_rejection(&shortage),
            Some(ChannelRejection::ResourceShortage)
        );

        let unrelated = anyhow::anyhow!("SSH connection is closed; reconnect required");
        assert_eq!(channel_rejection(&unrelated), None);
    }

    /// Trusting an unknown host must not fail just because the key cannot be
    /// persisted (read-only profile, sandboxed launch, locked file).
    #[cfg(windows)]
    #[tokio::test]
    async fn trusted_key_survives_an_unwritable_known_hosts() {
        use russh::client::Handler as _;
        use russh::keys::ssh_key;
        use russh::keys::ssh_key::rand_core::UnwrapErr;

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, b"").expect("empty known_hosts");
        let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).expect("read-only");

        let mut rng = UnwrapErr(getrandom::SysRng);
        let private =
            ssh_key::PrivateKey::random(&mut rng, ssh_key::Algorithm::Ed25519).expect("test key");
        let key = russh::keys::PublicKeyOrCertificate::PublicKey {
            key: private.public_key().clone(),
            hash_alg: None,
        };

        let error = Arc::new(Mutex::new(None));
        let warning = Arc::new(Mutex::new(None));
        let mut handler = ClientHandler {
            host: "example.test".into(),
            port: 22,
            known_hosts_paths: vec![path.clone()],
            accept_unknown: true,
            error: error.clone(),
            warning: warning.clone(),
        };

        let accepted = handler.check_server_key(&key).await.expect("trusted");
        assert!(accepted, "the connection must proceed for this session");
        let warning = warning.lock().await.clone().expect("warning");
        assert!(
            warning.contains("could not save the key"),
            "unexpected warning: {warning}"
        );
        assert!(error.lock().await.is_none());

        let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(&path, permissions);
    }

    /// A broken primary file must not stop the fallback from being consulted.
    #[test]
    fn malformed_primary_known_hosts_falls_back_to_the_next_candidate() {
        use russh::keys::ssh_key;
        use russh::keys::ssh_key::rand_core::UnwrapErr;

        let dir = tempfile::tempdir().expect("temp dir");
        let primary = dir.path().join("known_hosts");
        // The line matches the host but carries an unparsable key, so the
        // reader fails before it can reach the fallback.
        std::fs::write(&primary, "build.test ssh-ed25519 not-base64!!\n").expect("malformed");

        let mut rng = UnwrapErr(getrandom::SysRng);
        let private =
            ssh_key::PrivateKey::random(&mut rng, ssh_key::Algorithm::Ed25519).expect("test key");
        let key = private.public_key().clone();
        let fallback = dir.path().join("fallback-known_hosts");
        known_hosts::learn_known_hosts_path("build.test", 22, &key, &fallback).expect("learn");

        let accepted =
            check_known_hosts_paths(&[primary.clone(), fallback], "build.test", 22, &key)
                .expect("the fallback must be consulted");
        assert!(accepted);

        // With only the malformed candidate, the error is reported instead of
        // a silent "unknown host".
        assert!(
            check_known_hosts_paths(&[primary], "build.test", 22, &key).is_err(),
            "no candidate was readable, so the failure must surface"
        );
    }

    /// A key mismatch anywhere is fatal; a later file must not mask it.
    #[test]
    fn a_changed_host_key_is_fatal_even_with_a_fallback() {
        use russh::keys::ssh_key;
        use russh::keys::ssh_key::rand_core::UnwrapErr;

        let dir = tempfile::tempdir().expect("temp dir");
        let primary = dir.path().join("known_hosts");
        let mut rng = UnwrapErr(getrandom::SysRng);
        let recorded =
            ssh_key::PrivateKey::random(&mut rng, ssh_key::Algorithm::Ed25519).expect("old key");
        known_hosts::learn_known_hosts_path("changed.test", 22, recorded.public_key(), &primary)
            .expect("learn");

        let replacement =
            ssh_key::PrivateKey::random(&mut rng, ssh_key::Algorithm::Ed25519).expect("new key");
        let result = check_known_hosts_paths(
            &[primary, dir.path().join("missing")],
            "changed.test",
            22,
            replacement.public_key(),
        );
        assert!(
            matches!(result, Err(russh::keys::Error::KeyChanged { .. })),
            "unexpected result: {result:?}"
        );
    }

    /// When the standard file cannot be written, the key goes to the
    /// app-owned fallback so the next connection does not ask again.
    #[tokio::test]
    async fn trusted_key_is_saved_to_the_fallback_when_the_standard_file_fails() {
        use russh::client::Handler as _;
        use russh::keys::ssh_key;
        use russh::keys::ssh_key::rand_core::UnwrapErr;

        let dir = tempfile::tempdir().expect("temp dir");
        // A regular file where the primary expects a directory makes both the
        // read and the append fail on every platform, without depending on
        // file permissions.
        let not_a_dir = dir.path().join("not-a-dir");
        std::fs::write(&not_a_dir, b"x").expect("blocking file");
        let blocked = not_a_dir.join("known_hosts");
        let fallback = dir.path().join("cobdeck-known_hosts");

        let mut rng = UnwrapErr(getrandom::SysRng);
        let private =
            ssh_key::PrivateKey::random(&mut rng, ssh_key::Algorithm::Ed25519).expect("test key");
        let key = russh::keys::PublicKeyOrCertificate::PublicKey {
            key: private.public_key().clone(),
            hash_alg: None,
        };

        let error = Arc::new(Mutex::new(None));
        let warning = Arc::new(Mutex::new(None));
        let mut handler = ClientHandler {
            host: "fallback.test".into(),
            port: 22,
            known_hosts_paths: vec![blocked, fallback.clone()],
            accept_unknown: true,
            error: error.clone(),
            warning: warning.clone(),
        };

        assert!(handler.check_server_key(&key).await.expect("trusted"));
        assert!(
            warning.lock().await.is_none(),
            "a successful fallback write is not a warning"
        );
        let saved = std::fs::read_to_string(&fallback).expect("fallback file");
        assert!(saved.contains("fallback.test"));

        // The same key is accepted from the fallback on the next connection.
        let mut again = ClientHandler {
            host: "fallback.test".into(),
            port: 22,
            known_hosts_paths: vec![dir.path().join("known_hosts"), fallback],
            accept_unknown: false,
            error: error.clone(),
            warning: warning.clone(),
        };
        assert!(again.check_server_key(&key).await.expect("known host"));
        assert!(error.lock().await.is_none());
    }
}
