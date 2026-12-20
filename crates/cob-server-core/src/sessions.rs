//! In-process local session host.
//!
//! [`SessionHost`] is the single authoritative registry for server-side local
//! session lifecycle. It creates real PTY sessions through
//! `cob_session::spawn_local` and exposes create, list, get and close without
//! copying any terminal or process logic.
//!
//! Frame and event consumption and protocol mapping are added by later waves.
//! Today the host creates no workspace association and tears down none: a
//! session lives independently of any open workspace and of the client
//! connection that asked for it.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use cob_session::{SessionConfig, SessionHandle, SessionId, spawn_local};

/// Failure while creating or closing a hosted session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionHostError {
    /// `cob_session::spawn_local` failed to start the local process.
    Spawn(String),
    /// No session with this id is registered.
    NotFound(SessionId),
}

impl fmt::Display for SessionHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(message) => write!(f, "failed to spawn session: {message}"),
            Self::NotFound(id) => write!(f, "session not found: {id}"),
        }
    }
}

impl std::error::Error for SessionHostError {}

/// Authoritative registry of every local session owned by one server process.
///
/// The host is shared across connection threads. Spawning and terminating a
/// process never happens while the registry lock is held.
pub struct SessionHost {
    sessions: Mutex<HashMap<SessionId, Arc<SessionHandle>>>,
}

impl SessionHost {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Spawn a local PTY session and register its handle by session id.
    pub fn create(&self, config: SessionConfig) -> Result<Arc<SessionHandle>, SessionHostError> {
        // Spawn outside the registry lock: process creation can block and the
        // host is shared by every connection thread.
        let handle =
            spawn_local(config).map_err(|error| SessionHostError::Spawn(error.to_string()))?;
        let id = handle.id();
        let handle = Arc::new(handle);
        self.lock_sessions().insert(id, Arc::clone(&handle));
        Ok(handle)
    }

    /// Every registered session, including sessions that exited but were not
    /// closed yet, ordered by ascending session id.
    pub fn list(&self) -> Vec<Arc<SessionHandle>> {
        let mut sessions: Vec<Arc<SessionHandle>> =
            self.lock_sessions().values().cloned().collect();
        sessions.sort_unstable_by_key(|handle| handle.id());
        sessions
    }

    /// Look up one registered session by id.
    pub fn get(&self, id: SessionId) -> Option<Arc<SessionHandle>> {
        self.lock_sessions().get(&id).cloned()
    }

    /// Remove a session from the registry and explicitly kill its process,
    /// even when other holders still own a handle clone. Returns immediately;
    /// callers observe termination through the handle's metadata and events.
    pub fn close(&self, id: SessionId) -> Result<(), SessionHostError> {
        let handle = {
            let mut sessions = self.lock_sessions();
            sessions.remove(&id).ok_or(SessionHostError::NotFound(id))?
        };
        handle.kill();
        Ok(())
    }

    /// Number of registered sessions.
    pub fn len(&self) -> usize {
        self.lock_sessions().len()
    }

    /// Whether no session is registered.
    pub fn is_empty(&self) -> bool {
        self.lock_sessions().is_empty()
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Arc<SessionHandle>>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for SessionHost {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Closes every tracked session when the test ends, including on panic.
    struct Cleanup<'a> {
        host: &'a SessionHost,
        ids: Vec<SessionId>,
    }

    impl<'a> Cleanup<'a> {
        fn new(host: &'a SessionHost) -> Self {
            Self {
                host,
                ids: Vec::new(),
            }
        }

        fn track(&mut self, id: SessionId) -> SessionId {
            self.ids.push(id);
            id
        }
    }

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for id in self.ids.drain(..) {
                let _ = self.host.close(id);
            }
        }
    }

    fn config(label: &str, program: &str, args: &[&str]) -> SessionConfig {
        SessionConfig {
            program: Some(program.to_string()),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            label: label.to_string(),
            cols: 80,
            rows: 24,
            ..SessionConfig::default()
        }
    }

    #[cfg(windows)]
    fn short_lived(label: &str) -> SessionConfig {
        config(label, "cmd.exe", &["/c", "exit 7"])
    }

    #[cfg(not(windows))]
    fn short_lived(label: &str) -> SessionConfig {
        config(label, "/bin/sh", &["-c", "exit 7"])
    }

    #[cfg(windows)]
    fn long_lived(label: &str) -> SessionConfig {
        config(label, "cmd.exe", &["/c", "ping -n 30 127.0.0.1 >nul"])
    }

    #[cfg(not(windows))]
    fn long_lived(label: &str) -> SessionConfig {
        config(label, "/bin/sh", &["-c", "sleep 30"])
    }

    /// Poll `ready` until it holds or `timeout` elapses.
    fn wait_until(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if ready() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn session_host_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<SessionHost>();
    }

    #[test]
    fn create_registers_sessions_with_unique_ids_and_labels() {
        let host = SessionHost::default();
        let mut cleanup = Cleanup::new(&host);
        assert!(host.is_empty());
        assert_eq!(host.len(), 0);

        let first = host.create(long_lived("alpha")).expect("spawn first");
        cleanup.track(first.id());
        let second = host.create(long_lived("beta")).expect("spawn second");
        cleanup.track(second.id());

        assert_ne!(first.id(), second.id());
        assert_eq!(host.len(), 2);
        assert!(!host.is_empty());
        assert_eq!(first.label(), "alpha");
        assert_eq!(first.meta().name, "alpha");
        assert_eq!(second.label(), "beta");
        assert_eq!(second.meta().name, "beta");

        let listed = host.list();
        let ids: Vec<SessionId> = listed.iter().map(|handle| handle.id()).collect();
        assert_eq!(ids, vec![first.id(), second.id()]);
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));

        let found = host.get(first.id()).expect("get first");
        assert_eq!(found.id(), first.id());
        let unknown = second.id().saturating_add(10_000);
        assert!(host.get(unknown).is_none());
        assert_eq!(host.len(), 2);

        host.close(second.id()).expect("close second");
        assert_eq!(host.len(), 1);
        assert!(host.get(second.id()).is_none());
        assert_eq!(host.list()[0].id(), first.id());
    }

    #[test]
    fn short_lived_session_reports_exit_code_while_listed() {
        let host = SessionHost::new();
        let mut cleanup = Cleanup::new(&host);
        let handle = host.create(short_lived("short")).expect("spawn short");
        let id = cleanup.track(handle.id());

        assert!(
            wait_until(Duration::from_secs(15), || handle
                .meta()
                .exit_code
                .is_some()),
            "short-lived session never reported an exit code"
        );
        assert_eq!(handle.meta().exit_code, Some(7));

        // The exited session stays registered until closed so callers can read
        // its exit code.
        let listed = host.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id(), id);
        assert!(host.get(id).is_some());

        host.close(id).expect("close exited session");
        assert!(host.is_empty());
        assert!(host.get(id).is_none());
    }

    #[test]
    fn close_unknown_id_returns_not_found() {
        let host = SessionHost::new();
        let unknown = 9_999_999;
        let error = host.close(unknown).expect_err("unknown id");
        assert_eq!(error, SessionHostError::NotFound(unknown));
        assert!(error.to_string().contains("not found"));
        assert!(host.is_empty());
    }

    #[test]
    fn close_terminates_long_lived_session_despite_external_handle() {
        let host = SessionHost::new();
        let handle = host.create(long_lived("long")).expect("spawn long");
        let id = handle.id();
        // A caller keeps its own handle clone outside the registry.
        let external: Arc<SessionHandle> = Arc::clone(&handle);
        assert!(external.meta().exit_code.is_none());

        host.close(id).expect("close long");
        assert!(host.get(id).is_none());
        assert!(host.list().is_empty());
        assert_eq!(
            host.close(id).expect_err("second close"),
            SessionHostError::NotFound(id)
        );

        // `SessionHandle::kill` ends the actor with no exit code, so the kill
        // is observed through the end timestamp on the retained handle.
        assert!(
            wait_until(Duration::from_secs(10), || external
                .meta()
                .ended_ms
                .is_some()),
            "the external handle never observed the kill"
        );
        assert!(
            external.meta().exit_code.is_none(),
            "a killed session reports no exit code"
        );
    }

    #[test]
    fn core_exposes_session_host() {
        let core = crate::Core::new();
        let host = core.sessions();
        assert!(host.is_empty());
        let mut cleanup = Cleanup::new(host);
        let handle = host.create(long_lived("core")).expect("spawn via core");
        cleanup.track(handle.id());

        let listed = host.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id(), handle.id());
        assert_eq!(listed[0].meta().name, "core");

        host.close(handle.id()).expect("close via core");
        assert!(host.is_empty());
    }
}
