//! Persistent transport for `cobdeck-server`: a private local IPC endpoint
//! owned by a long-lived daemon process, plus the stdio bridge used by
//! `--attach`.
//!
//! `--stdio` remains a standalone process that owns the state lock and the
//! core for the lifetime of one connection. `--daemon` acquires the same
//! [`ServerLock`], owns one shared [`Core`], and serves every accepted client
//! with its own [`Connection`] on its own thread, so client disconnects do not
//! discard workspace state. `--attach` connects stdin/stdout to that endpoint
//! and starts a detached daemon when none is listening.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use cob_server_core::Core;
use cob_server_protocol::{
    ClientMessage, ErrorCode, FrameError, ProtocolError, ServerMessage, decode, read_frame,
    write_message,
};

use crate::state::{LockError, ServerLock, StateLayout};
use crate::{CancelRegistry, Connection, Progress, ServerConfig};

/// How long `--attach` waits for a daemon it just started to accept.
pub const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// Local IPC endpoint used by the daemon and by `--attach`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcEndpoint {
    #[cfg(unix)]
    UnixSocket(PathBuf),
    #[cfg(windows)]
    NamedPipe(String),
}

impl IpcEndpoint {
    /// Human-readable endpoint name for diagnostics.
    pub fn display(&self) -> String {
        match self {
            #[cfg(unix)]
            Self::UnixSocket(path) => path.display().to_string(),
            #[cfg(windows)]
            Self::NamedPipe(name) => name.clone(),
        }
    }
}

/// Derive the stable local endpoint for `layout`.
///
/// Call after `layout.ensure()` (or through [`run_daemon`] / [`run_attach`]) so
/// the state root exists and canonicalizes to the same path in every process.
/// Unix uses a private socket under `run/`; Windows uses a named pipe whose
/// name is derived from a hash of the normalized state root (never a TCP port).
pub fn ipc_endpoint(layout: &StateLayout) -> io::Result<IpcEndpoint> {
    #[cfg(unix)]
    {
        Ok(IpcEndpoint::UnixSocket(
            layout.run_dir().join("server.sock"),
        ))
    }
    #[cfg(windows)]
    {
        use cob_brand::SLUG;
        use sha1::{Digest, Sha1};

        let key = canonical_state_key(layout.root())?;
        let digest = Sha1::digest(key.as_bytes());
        let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(IpcEndpoint::NamedPipe(format!(
            r"\\.\pipe\{SLUG}-server-{}",
            &hash[..16]
        )))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = layout;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "local daemon transport is not supported on this platform",
        ))
    }
}

#[cfg(windows)]
fn canonical_state_key(root: &Path) -> io::Result<String> {
    let canonical = match std::fs::canonicalize(root) {
        Ok(path) => path,
        Err(_) => std::path::absolute(root)?,
    };
    let text = canonical.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    Ok(text.to_lowercase())
}

/// Connect to an existing daemon endpoint.
pub fn connect_endpoint(endpoint: &IpcEndpoint) -> io::Result<IpcStream> {
    match endpoint {
        #[cfg(unix)]
        IpcEndpoint::UnixSocket(path) => Ok(IpcStream {
            inner: std::os::unix::net::UnixStream::connect(path)?,
        }),
        #[cfg(windows)]
        IpcEndpoint::NamedPipe(name) => win::connect(name),
        #[cfg(not(any(unix, windows)))]
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "local daemon transport is not supported on this platform",
        )),
    }
}

#[cfg(unix)]
pub struct IpcStream {
    inner: std::os::unix::net::UnixStream,
}

#[cfg(unix)]
impl IpcStream {
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            inner: self.inner.try_clone()?,
        })
    }

    fn shutdown_write(&self) -> io::Result<()> {
        self.inner.shutdown(std::net::Shutdown::Write)
    }
}

#[cfg(unix)]
impl Read for IpcStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

#[cfg(unix)]
impl Write for IpcStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(windows)]
pub use win::IpcStream;

// Declared before Connection so its Drop runs after all connection cleanup,
// including EOF and transport errors. No PID lookup or external signals.
struct RetirementCheck(Arc<Core>);

impl Drop for RetirementCheck {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.0.retire_if_idle(|| std::process::exit(0));
        }
    }
}

enum Input {
    Message(ClientMessage),
    DecodeError(ProtocolError),
    FrameError(FrameError),
    Eof,
    Wake,
}

/// Drive one protocol connection over `reader`/`writer`.
///
/// Frames and event wake-ups share one bounded channel. Wake-ups are
/// coalesced: if the channel is full the loop already has pending work and
/// will poll events before blocking again. The reader thread decodes frames so
/// a `Cancel` flips its token as soon as the bytes arrive; everything else is
/// forwarded to the connection loop, which is the single writer for `writer`.
/// `files.search`, `files.find`, and read-only Git queries
/// (`git.status`/`diff`/`log`/`show`/`branches`) run on worker threads; the
/// loop keeps serving other requests and heartbeats, then writes completed
/// responses on its own thread.
///
/// Limits of this transport:
/// - Git queries cooperate with cancellation. The connection replies immediately
///   and discards late results from blocking steps. Git writes use a bounded
///   Core FIFO and can only be cancelled before execution.
/// - Read-only worker threads are not capped; each request starts one
///   OS thread that exits once its work finishes or is cancelled.
pub fn drive_connection<R, W>(
    reader: R,
    writer: W,
    config: ServerConfig,
    core: Arc<Core>,
) -> Result<(), FrameError>
where
    R: Read + Send + 'static,
    W: Write,
{
    let daemon = config
        .capabilities
        .iter()
        .any(|c| c == cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE);
    let _retirement = daemon.then(|| RetirementCheck(core.clone()));
    let mut connection = Connection::with_core(config, core);
    let mut out = writer;

    let (input_tx, input_rx) = sync_channel::<Input>(16);
    let wake_input = input_tx.clone();
    connection.set_event_wake(move || {
        let _ = wake_input.try_send(Input::Wake);
    });
    let cancel_registry = CancelRegistry::new();
    connection.set_cancel_registry(cancel_registry.clone());
    let frame_tx: SyncSender<Input> = input_tx;
    std::thread::spawn(move || {
        let mut reader = io::BufReader::new(reader);
        loop {
            match read_frame(&mut reader) {
                Ok(Some(frame)) => match decode::<ClientMessage>(&frame) {
                    Ok(message) => {
                        if let ClientMessage::Cancel { id } = &message {
                            cancel_registry.cancel(*id);
                        }
                        if frame_tx.send(Input::Message(message)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        if frame_tx.send(Input::DecodeError(error)).is_err() {
                            break;
                        }
                    }
                },
                Ok(None) => {
                    let _ = frame_tx.send(Input::Eof);
                    break;
                }
                Err(error) => {
                    let _ = frame_tx.send(Input::FrameError(error));
                    break;
                }
            }
        }
    });

    loop {
        let wait = connection.next_tick_in(Instant::now());
        match input_rx.recv_timeout(wait) {
            Ok(Input::Message(message)) => {
                if connection.on_message(message, &mut out)? == Progress::Close {
                    break;
                }
                if connection.poll_events(&mut out)? == Progress::Close {
                    break;
                }
            }
            Ok(Input::DecodeError(error)) => {
                write_message(&mut out, &ServerMessage::Error { error })?;
            }
            Ok(Input::Eof) => break,
            Ok(Input::FrameError(FrameError::TooLarge { limit })) => {
                let _ = write_message(
                    &mut out,
                    &ServerMessage::Error {
                        error: ProtocolError::new(
                            ErrorCode::FrameTooLarge,
                            format!("frame exceeds {limit} bytes"),
                        ),
                    },
                );
                break;
            }
            Ok(Input::FrameError(error)) => return Err(error),
            Ok(Input::Wake) => {
                if connection.poll_events(&mut out)? == Progress::Close {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if connection.on_tick(Instant::now(), &mut out)? == Progress::Close {
                    break;
                }
                if connection.poll_events(&mut out)? == Progress::Close {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    out.flush()?;
    Ok(())
}

fn log_connection_error(error: &FrameError) {
    if let FrameError::Io(io_error) = error
        && matches!(
            io_error.kind(),
            io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::NotConnected
        )
    {
        log::debug!("daemon: client disconnected: {io_error}");
        return;
    }
    log::warn!("daemon: connection ended: {error}");
}

/// Run the persistent daemon until the process is terminated.
///
/// Acquires the state-directory [`ServerLock`] first, so a second daemon for
/// the same state root fails with [`LockError::AlreadyRunning`] before binding
/// any endpoint. Every accepted connection runs one [`Connection`] over the
/// shared [`Core`] on its own thread; closing a connection leaves the daemon
/// and its workspaces intact.
pub fn run_daemon(layout: &StateLayout, config: ServerConfig, core: Core) -> anyhow::Result<()> {
    layout.ensure()?;
    let _lock = ServerLock::acquire(layout).map_err(|error| match error {
        LockError::Io(io_error) => {
            anyhow::Error::new(io_error).context("failed to lock the state directory")
        }
        other => anyhow::Error::new(other),
    })?;
    let endpoint = ipc_endpoint(layout).context("failed to derive the daemon endpoint")?;
    let core = Arc::new(core.with_session_store(layout.sessions_dir())?);
    let mut config = config;
    config
        .capabilities
        .push(cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE.into());
    spawn_session_reaper(&core, config.session_idle_ttl_secs);
    serve_endpoint(endpoint, config, core)
}

/// The desktop holds the write end of stdin for its entire lifetime. A
/// second window gets a new connection, not another process. Even a crash
/// closes this pipe, without relying on PID polling or a shutdown RPC.
pub fn run_local(layout: &StateLayout, mut config: ServerConfig, core: Core) -> anyhow::Result<()> {
    let core = Arc::new(core.with_session_store(layout.sessions_dir())?);
    config
        .capabilities
        .push(cob_server_protocol::CAPABILITY_LOCAL.into());
    spawn_session_reaper(&core, config.session_idle_ttl_secs);
    #[cfg(windows)]
    let endpoint =
        IpcEndpoint::NamedPipe(format!(r"\\.\pipe\cobdeck-local-{}", uuid::Uuid::new_v4()));
    #[cfg(not(windows))]
    let endpoint = ipc_endpoint(layout)?;
    let notice = cob_server_protocol::LocalEndpoint {
        endpoint: endpoint.display(),
        pid: std::process::id(),
    };
    let (done, wait) = sync_channel(2);
    let owner = done.clone();
    std::thread::Builder::new()
        .name("desktop-lifetime".into())
        .spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            let _ = owner.send(Ok(()));
        })?;
    let shared = core.clone();
    std::thread::Builder::new()
        .name("desktop-ipc".into())
        .spawn(move || {
            let _ = done.send(serve_endpoint(endpoint, config, shared));
        })?;
    // The endpoint is disclosed only through the inherited pipe. The
    // client retries while the first listener instance is being created.
    writeln!(io::stdout(), "{}", serde_json::to_string(&notice)?)?;
    io::stdout().flush()?;
    let result = wait.recv()?;
    for session in core.sessions().list() {
        let _ = core.sessions().close(session.id());
    }
    #[cfg(unix)]
    let _ = std::fs::remove_file(notice.endpoint);
    result
}

fn serve_endpoint(
    endpoint: IpcEndpoint,
    config: ServerConfig,
    core: Arc<Core>,
) -> anyhow::Result<()> {
    match endpoint {
        #[cfg(unix)]
        IpcEndpoint::UnixSocket(path) => serve_unix(&path, config, core),
        #[cfg(windows)]
        IpcEndpoint::NamedPipe(name) => win::serve(&name, config, core),
        #[cfg(not(any(unix, windows)))]
        _ => {
            let _ = (config, core);
            anyhow::bail!("daemon mode is not supported on this platform")
        }
    }
}

/// How often the daemon checks detached sessions for expiry. Short enough to
/// reap promptly in tests, capped at one minute for a week-long default.
fn reaper_interval(ttl_secs: u64) -> Duration {
    Duration::from_secs((ttl_secs / 4).clamp(1, 60))
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Reap detached sessions that have been idle past the daemon TTL. Runs for
/// the daemon process lifetime; a TTL of `0` disables it.
fn spawn_session_reaper(core: &Arc<Core>, ttl_secs: u64) {
    if ttl_secs == 0 {
        return;
    }
    let core = Arc::clone(core);
    let interval = reaper_interval(ttl_secs);
    if let Err(error) = std::thread::Builder::new()
        .name("session-reaper".to_string())
        .spawn(move || {
            loop {
                std::thread::sleep(interval);
                if core.reap_sessions(unix_now_secs(), ttl_secs) {
                    log::info!("daemon: last session expired");
                    std::process::exit(0);
                }
            }
        })
    {
        log::warn!("daemon: failed to start session reaper: {error}");
    }
}

#[cfg(unix)]
fn serve_unix(path: &Path, config: ServerConfig, core: Arc<Core>) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    // The lock is held, so any socket still at this path belongs to a dead
    // process and is safe to remove before binding.
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("failed to remove stale daemon socket"),
    }
    let listener = UnixListener::bind(path).context("failed to bind daemon socket")?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .context("failed to restrict daemon socket permissions")?;
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let connection_config = config.clone();
                let connection_core = Arc::clone(&core);
                std::thread::spawn(move || match stream.try_clone() {
                    Ok(reader) => {
                        if let Err(error) =
                            drive_connection(reader, stream, connection_config, connection_core)
                        {
                            log_connection_error(&error);
                        }
                    }
                    Err(error) => log::warn!("daemon: failed to clone connection: {error}"),
                });
            }
            Err(error) => log::warn!("daemon: accept failed: {error}"),
        }
    }
    Ok(())
}

/// How `--attach` starts a daemon when none is listening.
pub struct DaemonLaunch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl DaemonLaunch {
    pub fn new(program: impl Into<PathBuf>, args: Vec<OsString>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }
}

fn spawn_detached(launch: &DaemonLaunch) -> anyhow::Result<Child> {
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and only touches the child
        // process after fork.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    command
        .spawn()
        .with_context(|| format!("failed to start server daemon {}", launch.program.display()))
}

fn endpoint_missing(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::WouldBlock
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_FILE_NOT_FOUND / ERROR_PIPE_BUSY as raw codes.
        matches!(error.raw_os_error(), Some(2) | Some(231))
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Bridge stdin/stdout to the daemon endpoint, starting a detached daemon when
/// none is listening. The bridge never stops the daemon; EOF or closing the
/// endpoint only ends this bridge and its connection.
pub fn run_attach(layout: &StateLayout, launch: DaemonLaunch) -> anyhow::Result<()> {
    layout
        .ensure()
        .context("failed to prepare the state directory")?;
    let endpoint = ipc_endpoint(layout).context("failed to derive the daemon endpoint")?;
    let stream = match connect_endpoint(&endpoint) {
        Ok(stream) => stream,
        Err(first_error) => {
            if !endpoint_missing(&first_error) {
                return Err(anyhow::Error::new(first_error)).with_context(|| {
                    format!(
                        "failed to connect to server daemon at {}",
                        endpoint.display()
                    )
                });
            }
            let mut child = spawn_detached(&launch)?;
            let deadline = Instant::now() + DAEMON_CONNECT_TIMEOUT;
            let mut last_error;
            loop {
                match connect_endpoint(&endpoint) {
                    Ok(stream) => break stream,
                    Err(error) => last_error = error,
                }
                if Instant::now() >= deadline {
                    let status = match child.try_wait() {
                        Ok(Some(status)) => format!(" (daemon exited with {status})"),
                        _ => String::new(),
                    };
                    anyhow::bail!(
                        "timed out after {} ms waiting for server daemon at {}: {last_error}{status}",
                        DAEMON_CONNECT_TIMEOUT.as_millis(),
                        endpoint.display()
                    );
                }
                std::thread::sleep(CONNECT_RETRY_INTERVAL);
            }
        }
    };
    bridge_stdio(stream)
}

#[cfg(unix)]
#[derive(Default)]
struct BridgeState {
    stdin_done: bool,
    endpoint_done: bool,
}

#[cfg(unix)]
fn bridge_stdio(stream: IpcStream) -> anyhow::Result<()> {
    use std::sync::{Condvar, Mutex};

    let mut writer_stream = stream
        .try_clone()
        .context("failed to duplicate daemon socket")?;
    let shared = Arc::new((Mutex::new(BridgeState::default()), Condvar::new()));
    let reader_shared = Arc::clone(&shared);
    let reader = std::thread::spawn(move || {
        let mut stream = stream;
        let mut stdout = io::stdout().lock();
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
            }
        }
        let (lock, condvar) = &*reader_shared;
        if let Ok(mut state) = lock.lock() {
            state.endpoint_done = true;
            condvar.notify_all();
        }
    });
    let writer_shared = Arc::clone(&shared);
    let writer = std::thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => {
                    let _ = writer_stream.shutdown_write();
                    break;
                }
                Ok(n) => {
                    if writer_stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let (lock, condvar) = &*writer_shared;
        if let Ok(mut state) = lock.lock() {
            state.stdin_done = true;
            condvar.notify_all();
        }
    });

    let (lock, condvar) = &*shared;
    let mut state = lock
        .lock()
        .map_err(|_| anyhow::anyhow!("bridge state lock poisoned"))?;
    while !state.stdin_done && !state.endpoint_done {
        state = condvar
            .wait(state)
            .map_err(|_| anyhow::anyhow!("bridge state lock poisoned"))?;
    }
    if state.endpoint_done {
        drop(state);
        let _ = reader.join();
        return Ok(());
    }
    // stdin finished and its write half is shut down; the daemon flushes and
    // closes after reading EOF. Wait for that close within a bounded time.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.endpoint_done {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let (guard, timeout) = condvar
            .wait_timeout(state, deadline - now)
            .map_err(|_| anyhow::anyhow!("bridge state lock poisoned"))?;
        state = guard;
        if timeout.timed_out() {
            break;
        }
    }
    let closed = state.endpoint_done;
    drop(state);
    if closed {
        let _ = reader.join();
        let _ = writer.join();
    }
    Ok(())
}

#[cfg(windows)]
fn bridge_stdio(stream: IpcStream) -> anyhow::Result<()> {
    win::bridge_stdio(stream)
}

#[cfg(windows)]
mod win {
    use std::io::{self, Read, Write};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use anyhow::Context;
    use cob_server_core::Core;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED,
        ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
        ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    use super::{drive_connection, log_connection_error};
    use crate::ServerConfig;

    const INFINITE_WAIT: u32 = 0xFFFF_FFFF;
    /// How long buffered pipe output may stay quiet after stdin EOF before the
    /// client closes its handle; named pipes have no write half-close.
    const EOF_DRAIN_QUIET: Duration = Duration::from_millis(100);
    const CANCEL_READ_TIMEOUT: Duration = Duration::from_secs(2);

    fn wide_string(value: &str) -> Vec<u16> {
        let mut wide: Vec<u16> = value.encode_utf16().collect();
        wide.push(0);
        wide
    }

    /// Duplex named-pipe client handle.
    ///
    /// One thread reads while another writes, so each direction owns its own
    /// event, and the read direction keeps its `OVERLAPPED` in a stable heap
    /// slot so the bridge can cancel it before closing the handle.
    struct PipeClient {
        handle: HANDLE,
        read_event: HANDLE,
        write_event: HANDLE,
        read_overlapped: *mut OVERLAPPED,
    }

    // SAFETY: the handle is a duplex byte pipe accessed through overlapped I/O;
    // `read_overlapped` is only issued by the single reader thread and only
    // passed to `CancelIoEx` from the bridge thread.
    unsafe impl Send for PipeClient {}
    unsafe impl Sync for PipeClient {}

    impl Drop for PipeClient {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
                CloseHandle(self.read_event);
                CloseHandle(self.write_event);
                drop(Box::from_raw(self.read_overlapped));
            }
        }
    }

    impl PipeClient {
        fn new(handle: HANDLE) -> io::Result<Self> {
            let read_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            if read_event.is_null() {
                let error = io::Error::last_os_error();
                unsafe { CloseHandle(handle) };
                return Err(error);
            }
            let write_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            if write_event.is_null() {
                let error = io::Error::last_os_error();
                unsafe {
                    CloseHandle(handle);
                    CloseHandle(read_event);
                }
                return Err(error);
            }
            let read_overlapped = Box::into_raw(Box::new(OVERLAPPED {
                hEvent: read_event,
                ..Default::default()
            }));
            Ok(Self {
                handle,
                read_event,
                write_event,
                read_overlapped,
            })
        }

        fn read_some(&self, buf: &mut [u8]) -> io::Result<usize> {
            let overlapped = self.read_overlapped;
            unsafe {
                (*overlapped).Internal = 0;
                (*overlapped).InternalHigh = 0;
                (*overlapped).hEvent = self.read_event;
                ResetEvent(self.read_event);
            }
            let mut received = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut received,
                    overlapped,
                )
            };
            if ok != 0 {
                return Ok(received as usize);
            }
            let code = unsafe { GetLastError() };
            if code != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            let wait = unsafe { WaitForSingleObject(self.read_event, INFINITE_WAIT) };
            if wait != WAIT_OBJECT_0 {
                let error = io::Error::last_os_error();
                unsafe { CancelIoEx(self.handle, overlapped) };
                return Err(error);
            }
            let completed =
                unsafe { GetOverlappedResult(self.handle, overlapped, &mut received, 0) };
            let code = unsafe { GetLastError() };
            if completed != 0 {
                Ok(received as usize)
            } else {
                Err(io::Error::from_raw_os_error(code as i32))
            }
        }

        fn write_all_bytes(&self, mut data: &[u8]) -> io::Result<()> {
            while !data.is_empty() {
                let mut overlapped = OVERLAPPED {
                    hEvent: self.write_event,
                    ..Default::default()
                };
                unsafe { ResetEvent(self.write_event) };
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(
                        self.handle,
                        data.as_ptr(),
                        data.len() as u32,
                        &mut written,
                        &mut overlapped,
                    )
                };
                if ok == 0 {
                    let code = unsafe { GetLastError() };
                    if code != ERROR_IO_PENDING {
                        return Err(io::Error::from_raw_os_error(code as i32));
                    }
                    let wait = unsafe { WaitForSingleObject(self.write_event, INFINITE_WAIT) };
                    if wait != WAIT_OBJECT_0 {
                        return Err(io::Error::last_os_error());
                    }
                    let completed =
                        unsafe { GetOverlappedResult(self.handle, &overlapped, &mut written, 0) };
                    if completed == 0 {
                        let code = unsafe { GetLastError() };
                        return Err(io::Error::from_raw_os_error(code as i32));
                    }
                }
                if written == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "named pipe write made no progress",
                    ));
                }
                data = &data[written as usize..];
            }
            Ok(())
        }

        fn flush_buffers(&self) -> io::Result<()> {
            let ok = unsafe { FlushFileBuffers(self.handle) };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        fn cancel_reads(&self) {
            unsafe { CancelIoEx(self.handle, self.read_overlapped) };
        }
    }

    pub struct IpcStream {
        inner: Arc<PipeClient>,
    }

    impl IpcStream {
        pub fn try_clone(&self) -> io::Result<Self> {
            Ok(Self {
                inner: Arc::clone(&self.inner),
            })
        }

        fn flush_buffers(&self) -> io::Result<()> {
            self.inner.flush_buffers()
        }

        fn cancel_reads(&self) {
            self.inner.cancel_reads();
        }
    }

    impl Read for IpcStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read_some(buf)
        }
    }

    impl Write for IpcStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.inner.write_all_bytes(buf)?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Server side of one accepted duplex named-pipe connection.
    ///
    /// The pipe instance is created with `FILE_FLAG_OVERLAPPED`, so each call
    /// issues an overlapped operation with its own event and waits for it. That
    /// lets the connection reader thread stay blocked in a read while the
    /// connection loop writes responses on the same pipe.
    struct ServerPipe {
        handle: HANDLE,
    }

    // SAFETY: concurrent reads and writes use separate per-call OVERLAPPED
    // values and events; the handle itself is immutable.
    unsafe impl Send for ServerPipe {}
    unsafe impl Sync for ServerPipe {}

    impl Drop for ServerPipe {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.handle) };
        }
    }

    impl ServerPipe {
        fn read_some(&self, buf: &mut [u8]) -> io::Result<usize> {
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut overlapped = OVERLAPPED {
                hEvent: event,
                ..Default::default()
            };
            let mut received = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut received,
                    &mut overlapped,
                )
            };
            let result = if ok != 0 {
                Ok(received as usize)
            } else {
                let code = unsafe { GetLastError() };
                if code != ERROR_IO_PENDING {
                    Err(io::Error::from_raw_os_error(code as i32))
                } else {
                    let wait = unsafe { WaitForSingleObject(event, INFINITE_WAIT) };
                    if wait != WAIT_OBJECT_0 {
                        let error = io::Error::last_os_error();
                        unsafe { CancelIoEx(self.handle, &overlapped) };
                        Err(error)
                    } else {
                        let completed = unsafe {
                            GetOverlappedResult(self.handle, &overlapped, &mut received, 0)
                        };
                        let code = unsafe { GetLastError() };
                        if completed != 0 {
                            Ok(received as usize)
                        } else {
                            Err(io::Error::from_raw_os_error(code as i32))
                        }
                    }
                }
            };
            unsafe { CloseHandle(event) };
            result
        }

        fn write_all_bytes(&self, mut data: &[u8]) -> io::Result<()> {
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut result = Ok(());
            while !data.is_empty() {
                let mut overlapped = OVERLAPPED {
                    hEvent: event,
                    ..Default::default()
                };
                unsafe { ResetEvent(event) };
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(
                        self.handle,
                        data.as_ptr(),
                        data.len() as u32,
                        &mut written,
                        &mut overlapped,
                    )
                };
                if ok == 0 {
                    let code = unsafe { GetLastError() };
                    if code != ERROR_IO_PENDING {
                        result = Err(io::Error::from_raw_os_error(code as i32));
                        break;
                    }
                    let wait = unsafe { WaitForSingleObject(event, INFINITE_WAIT) };
                    if wait != WAIT_OBJECT_0 {
                        result = Err(io::Error::last_os_error());
                        break;
                    }
                    let completed =
                        unsafe { GetOverlappedResult(self.handle, &overlapped, &mut written, 0) };
                    if completed == 0 {
                        let code = unsafe { GetLastError() };
                        result = Err(io::Error::from_raw_os_error(code as i32));
                        break;
                    }
                }
                if written == 0 {
                    result = Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "named pipe write made no progress",
                    ));
                    break;
                }
                data = &data[written as usize..];
            }
            unsafe { CloseHandle(event) };
            result
        }
    }

    struct ServerRead(Arc<ServerPipe>);

    impl Read for ServerRead {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read_some(buf)
        }
    }

    struct ServerWrite(Arc<ServerPipe>);

    impl Write for ServerWrite {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write_all_bytes(buf)?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Wait for one client on a fresh overlapped pipe instance.
    fn accept_client(handle: HANDLE) -> Result<(), u32> {
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(unsafe { GetLastError() });
        }
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let ok = unsafe { ConnectNamedPipe(handle, &mut overlapped) };
        let result = if ok != 0 {
            Ok(())
        } else {
            let code = unsafe { GetLastError() };
            if code == ERROR_PIPE_CONNECTED {
                Ok(())
            } else if code == ERROR_IO_PENDING {
                let wait = unsafe { WaitForSingleObject(event, INFINITE_WAIT) };
                if wait != WAIT_OBJECT_0 {
                    let error = unsafe { GetLastError() };
                    unsafe { CancelIoEx(handle, &overlapped) };
                    Err(error)
                } else {
                    let mut transferred = 0u32;
                    let completed =
                        unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 0) };
                    if completed != 0 {
                        Ok(())
                    } else {
                        Err(unsafe { GetLastError() })
                    }
                }
            } else {
                Err(code)
            }
        };
        unsafe { CloseHandle(event) };
        result
    }

    pub fn serve(name: &str, config: ServerConfig, core: Arc<Core>) -> anyhow::Result<()> {
        let wide = wide_string(name);
        loop {
            let handle = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    64 * 1024,
                    64 * 1024,
                    0,
                    std::ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                let error = io::Error::last_os_error();
                return Err(error).context("failed to create daemon pipe instance");
            }
            if let Err(code) = accept_client(handle) {
                unsafe { CloseHandle(handle) };
                if matches!(
                    code,
                    ERROR_NO_DATA | ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED
                ) {
                    // A client connected and left before ConnectNamedPipe.
                    continue;
                }
                log::warn!(
                    "daemon: ConnectNamedPipe failed: {}",
                    io::Error::from_raw_os_error(code as i32)
                );
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let pipe = Arc::new(ServerPipe { handle });
            let connection_config = config.clone();
            let connection_core = Arc::clone(&core);
            std::thread::spawn(move || {
                if let Err(error) = drive_connection(
                    ServerRead(Arc::clone(&pipe)),
                    ServerWrite(pipe),
                    connection_config,
                    connection_core,
                ) {
                    log_connection_error(&error);
                }
            });
        }
    }

    pub fn connect(name: &str) -> io::Result<IpcStream> {
        let wide = wide_string(name);
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::from_raw_os_error(
                unsafe { GetLastError() } as i32
            ));
        }
        PipeClient::new(handle).map(|inner| IpcStream {
            inner: Arc::new(inner),
        })
    }

    #[derive(Default)]
    struct BridgeState {
        stdin_done: bool,
        endpoint_done: bool,
        last_output: Option<Instant>,
    }

    pub fn bridge_stdio(stream: IpcStream) -> anyhow::Result<()> {
        let shared = Arc::new((Mutex::new(BridgeState::default()), Condvar::new()));
        let reader_stream = stream
            .try_clone()
            .context("failed to duplicate daemon pipe")?;
        let reader_shared = Arc::clone(&shared);
        let reader = std::thread::spawn(move || {
            let mut reader_stream = reader_stream;
            let mut stdout = io::stdout().lock();
            let mut buf = [0u8; 8192];
            loop {
                match reader_stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
                            break;
                        }
                        let (lock, condvar) = &*reader_shared;
                        if let Ok(mut state) = lock.lock() {
                            state.last_output = Some(Instant::now());
                            condvar.notify_all();
                        }
                    }
                }
            }
            let (lock, condvar) = &*reader_shared;
            if let Ok(mut state) = lock.lock() {
                state.endpoint_done = true;
                condvar.notify_all();
            }
        });
        let writer_stream = stream
            .try_clone()
            .context("failed to duplicate daemon pipe")?;
        let writer_shared = Arc::clone(&shared);
        let writer = std::thread::spawn(move || {
            let mut writer_stream = writer_stream;
            let mut stdin = io::stdin();
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if writer_stream.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let (lock, condvar) = &*writer_shared;
            if let Ok(mut state) = lock.lock() {
                state.stdin_done = true;
                condvar.notify_all();
            }
        });

        let (lock, condvar) = &*shared;
        {
            let mut state = lock
                .lock()
                .map_err(|_| anyhow::anyhow!("bridge state lock poisoned"))?;
            while !state.stdin_done && !state.endpoint_done {
                state = condvar
                    .wait(state)
                    .map_err(|_| anyhow::anyhow!("bridge state lock poisoned"))?;
            }
            if state.endpoint_done {
                drop(state);
                let _ = reader.join();
                return Ok(());
            }
        }
        let _ = writer.join();
        // Push everything already written to the daemon before closing. Then
        // give in-flight responses a quiet window to arrive: a named pipe has
        // no write half-close, so closing the handle is the EOF signal.
        let _ = stream.flush_buffers();
        let baseline = Instant::now();
        loop {
            let state = lock
                .lock()
                .map_err(|_| anyhow::anyhow!("bridge state lock poisoned"))?;
            if state.endpoint_done {
                drop(state);
                let _ = reader.join();
                return Ok(());
            }
            let last_activity = state.last_output.map_or(baseline, |at| at.max(baseline));
            let elapsed = last_activity.elapsed();
            if elapsed >= EOF_DRAIN_QUIET {
                break;
            }
            let _ = condvar.wait_timeout(state, EOF_DRAIN_QUIET - elapsed);
        }
        // Cancel the pending read so the reader thread leaves the handle, then
        // close the last handle so the daemon's connection sees EOF.
        let cancel_deadline = Instant::now() + CANCEL_READ_TIMEOUT;
        while !reader.is_finished() && Instant::now() < cancel_deadline {
            stream.cancel_reads();
            std::thread::sleep(Duration::from_millis(5));
        }
        if reader.is_finished() {
            let _ = reader.join();
        }
        drop(stream);
        Ok(())
    }
}
