//! Only fixed labels leave the Git subprocess boundary. Git diagnostics can
//! include credentials, arbitrary hook output and authenticated remote URLs.
use crate::error::CoreError;
use cob_server_protocol::{
    ErrorCode, GitPushParams, GitPushStatus, OperationResult, ProtocolError,
};
use std::{
    collections::VecDeque,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

type Snapshot = Arc<Mutex<GitPushStatus>>;
#[derive(Default)]
pub(crate) struct History(Mutex<VecDeque<(String, String, Snapshot)>>);

impl History {
    pub fn status(&self, workspace: &str, key: &str) -> Result<GitPushStatus, ProtocolError> {
        let entries = self.0.lock().unwrap();
        let (_, _, state) = entries
            .iter()
            .find(|(w, k, _)| w == workspace && k == key)
            .ok_or_else(|| ProtocolError::new(ErrorCode::NotFound, "push result unavailable"))?;
        Ok(state.lock().unwrap().clone())
    }

    pub fn run(&self, root: &Path, params: GitPushParams) -> Result<OperationResult, CoreError> {
        let state = Arc::new(Mutex::new(GitPushStatus {
            phase: "connecting".into(),
            error: None,
        }));
        if let Some(key) = params.idempotency_key {
            let mut entries = self.0.lock().unwrap();
            entries.retain(|(w, k, _)| w != &params.workspace_id || k != &key);
            entries.push_back((params.workspace_id, key, state.clone()));
            if entries.len() > 256 {
                entries.pop_front();
            }
        }
        let result = execute(root, state.clone(), Duration::from_secs(120));
        let mut snapshot = state.lock().unwrap();
        match &result {
            Ok(_) => snapshot.phase = "succeeded".into(),
            Err(error) => {
                snapshot.phase = if matches!(error.message.as_str(), UNKNOWN | TIMEOUT) {
                    "unknown"
                } else {
                    "failed"
                }
                .into();
                snapshot.error = Some(error.clone().into());
            }
        }
        result
    }
}

const TIMEOUT: &str = "push timed out; check the remote before retrying";
const UNKNOWN: &str = "push outcome unknown; check the remote before retrying";
fn unknown() -> CoreError {
    CoreError::new(ErrorCode::Internal, UNKNOWN)
}

fn execute(root: &Path, state: Snapshot, timeout: Duration) -> Result<OperationResult, CoreError> {
    let deadline = Instant::now() + timeout;
    // Use the configured destination, including pushRemote. Set up tracking
    // on first push without issuing a second network request after failure.
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["-c", "push.autoSetupRemote=true", "push", "--progress"])
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| CoreError::new(ErrorCode::Internal, "cannot start git push").retryable())?;
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(diagnostics(stderr, &state));
        })
        .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(unknown());
    }
    loop {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::new(ErrorCode::Internal, TIMEOUT));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(OperationResult::ok());
                }
                // A helper may still own the pipe after Git exits.
                return Err(rx
                    .recv_timeout(Duration::from_millis(250))
                    .unwrap_or_else(|_| unknown()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(unknown());
            }
        }
    }
}

fn diagnostics(mut pipe: impl Read, state: &Snapshot) -> CoreError {
    let mut buf = [0; 4096];
    let mut line = Vec::new();
    let mut error = unknown();
    while let Ok(n) = pipe.read(&mut buf) {
        if n == 0 {
            break;
        }
        for &byte in &buf[..n] {
            if byte == b'\r' || byte == b'\n' || line.len() == 4096 {
                inspect(&line, state, &mut error);
                line.clear();
            } else {
                line.push(byte);
            }
        }
    }
    inspect(&line, state, &mut error);
    error
}

fn inspect(line: &[u8], state: &Snapshot, error: &mut CoreError) {
    let text = String::from_utf8_lossy(line).to_ascii_lowercase();
    for (prefix, phase) in [
        ("enumerating objects", "enumerating"),
        ("counting objects", "counting"),
        ("compressing objects", "compressing"),
        ("writing objects", "writing"),
        ("remote:", "remote"),
    ] {
        if text.starts_with(prefix) {
            let mut snapshot = state.lock().unwrap();
            if snapshot.error.is_none() && snapshot.phase != "succeeded" {
                snapshot.phase = phase.into();
            }
            return;
        }
    }
    if [
        "authentication failed",
        "permission denied",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "error: 403",
        "error: 401",
    ]
    .iter()
    .any(|s| text.contains(s))
    {
        *error = CoreError::new(
            ErrorCode::PermissionDenied,
            "configure server Git credentials or AskPass and retry",
        );
    } else if text.contains("[rejected]") || text.contains("[remote rejected]") {
        *error = CoreError::new(
            ErrorCode::Conflict,
            "push rejected; check remote branch and policy",
        );
    } else if text.contains("not a git repository")
        && text.starts_with("fatal: not a git repository")
    {
        *error = CoreError::new(
            ErrorCode::NotARepository,
            "workspace is not a Git repository",
        );
    } else if text.contains("no configured push destination")
        || text.contains("has no upstream")
        || text.contains("not currently on a branch")
    {
        *error = CoreError::invalid_params("configure a push destination and branch");
    } else if text.contains("could not resolve host") || text.contains("failed to connect to") {
        *error = CoreError::new(ErrorCode::Internal, "cannot connect to Git remote").retryable();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state() -> Snapshot {
        Arc::new(Mutex::new(GitPushStatus {
            phase: "connecting".into(),
            error: None,
        }))
    }
    #[test]
    fn credentials_never_enter_progress_or_errors() {
        let state = state();
        let err=diagnostics(&b"Writing objects: 10% secret\rfatal: Authentication failed for https://user:secret@example.org"[..],&state);
        assert_eq!(state.lock().unwrap().phase, "writing");
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert!(!format!("{state:?} {err:?}").contains("secret"));
        let transient = diagnostics(
            &b"fatal: unable to access https://secret: Could not resolve host: example"[..],
            &state,
        );
        assert!(transient.retryable);
        assert!(!transient.message.contains("secret"));
        assert_eq!(
            diagnostics(&b"! [rejected] main"[..], &state).code,
            ErrorCode::Conflict
        );
    }
    #[test]
    fn deadline_never_promises_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let error = execute(dir.path(), state(), Duration::ZERO).unwrap_err();
        assert_eq!(error.message, TIMEOUT);
        assert!(!error.retryable);
    }
}
