//! Remote bootstrap for `cobdeck-server`: detect the target platform, install
//! the versioned binary under `~/.cobdeck/` through a temporary file and atomic
//! rename, verify its checksum and `--info`, and build the launch command that
//! bridges the stdio exec stream to the persistent server daemon (`--attach`).
//!
//! The flow is expressed against [`ServerTransport`] so it can be tested
//! without SSH; [`SshServerTransport`] is the real implementation on top of
//! [`cob_ssh::SshControl`]'s exec and SFTP channels.

use std::fmt;

use cob_brand::{HIDDEN_DIR, SLUG};
use cob_server_protocol::{PROTOCOL_VERSION, ServerInfo};
use cob_ssh::SshControl;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[cfg(feature = "test-support")]
pub mod test_support;

// Login startup files can write arbitrary bytes before /bin/sh runs, even
// without a newline. Frame the *start* of our output, never the protocol.
const START_MARKER: &str = "COBDECK_OUTPUT_V1:";
const START_SCRIPT: &str = "printf %s COBDECK_OUTPUT_V1:";

/// Command timeout for server bootstrap probes and installs.
const EXEC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// Output cap for bootstrap commands (`--info`, hashes and short diagnostics).
const EXEC_MAX_OUTPUT: usize = 64 * 1024;

/// Server build targets shipped (or planned) for remote hosts. Linux builds
/// use musl static linking so older remote glibc versions do not matter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerTarget {
    LinuxX86_64,
    LinuxAarch64,
    MacosX86_64,
    MacosAarch64,
}

impl ServerTarget {
    /// Parse the outputs of `uname -s` and `uname -m`.
    pub fn from_uname(os: &str, machine: &str) -> Result<Self, BootstrapError> {
        let os = os.trim().to_ascii_lowercase();
        let machine = machine.trim().to_ascii_lowercase();
        match (os.as_str(), machine.as_str()) {
            ("linux", "x86_64" | "amd64") => Ok(Self::LinuxX86_64),
            ("linux", "aarch64" | "arm64") => Ok(Self::LinuxAarch64),
            ("darwin" | "macos", "x86_64" | "amd64") => Ok(Self::MacosX86_64),
            ("darwin" | "macos", "aarch64" | "arm64") => Ok(Self::MacosAarch64),
            _ => Err(BootstrapError::UnsupportedPlatform { os, arch: machine }),
        }
    }

    pub fn rust_target(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "x86_64-unknown-linux-musl",
            Self::LinuxAarch64 => "aarch64-unknown-linux-musl",
            Self::MacosX86_64 => "x86_64-apple-darwin",
            Self::MacosAarch64 => "aarch64-apple-darwin",
        }
    }

    /// `std::env::consts::OS` value reported by `cobdeck-server --info`.
    pub fn os(self) -> &'static str {
        match self {
            Self::LinuxX86_64 | Self::LinuxAarch64 => "linux",
            Self::MacosX86_64 | Self::MacosAarch64 => "macos",
        }
    }

    /// `std::env::consts::ARCH` value reported by `cobdeck-server --info`.
    pub fn arch(self) -> &'static str {
        match self {
            Self::LinuxX86_64 | Self::MacosX86_64 => "x86_64",
            Self::LinuxAarch64 | Self::MacosAarch64 => "aarch64",
        }
    }
}

/// Outcome of a remote command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Minimal remote host abstraction used by the bootstrap flow.
#[allow(async_fn_in_trait)]
pub trait ServerTransport {
    /// Run one POSIX shell command (SSH exec).
    async fn exec(&self, command: &str) -> Result<CommandOutput, BootstrapError>;
    /// Upload bytes to an absolute remote path (SFTP create/write).
    async fn upload(&self, path: &str, bytes: &[u8]) -> Result<(), BootstrapError>;
}

// The login shell sees only a fixed launcher. Pass scripts over stdin
// for probes and installation, but preserve stdin for the attach protocol.
const DEPLOYMENT_SHELL: &str = r#"/bin/sh -c 'if [ -x /bin/bash ]; then exec /bin/bash --noprofile --norc "$@"; else exec /bin/sh "$@"; fi' sh"#;

/// SSH/SFTP implementation of [`ServerTransport`].
pub struct SshServerTransport<'a> {
    control: &'a SshControl,
}

impl<'a> SshServerTransport<'a> {
    pub fn new(control: &'a SshControl) -> Self {
        Self { control }
    }

    /// Open a non-resumable terminal after workspace bootstrap fails. Keep
    /// shell syntax and SSH channel setup out of the desktop pane lifecycle.
    pub async fn fallback_terminal(
        &self,
        config: &cob_ssh::SshConfig,
        start_dir: Option<&str>,
    ) -> Result<cob_ssh::SshSession, BootstrapError> {
        let shell = self
            .control
            .open_shell(config)
            .await
            .map_err(|error| BootstrapError::Remote(format!("{error:#}")))?;
        if let Some(dir) = start_dir.filter(|dir| {
            // A login shell might be csh. Its history expansion is active
            // inside single quotes, so leave such paths at the login home.
            dir.starts_with('/') && !dir.contains('!') && !dir.chars().any(char::is_control)
        }) {
            shell
                .terminal
                .write(format!("cd {}\r", shell_quote(dir)).into_bytes());
        }
        Ok(shell)
    }

    /// Resolve the login directory for deployment before host.info is available.
    /// Workspace operations use the connected Server after this step.
    pub async fn deployment_home(&self) -> Result<String, BootstrapError> {
        let output = self.exec("pwd -P").await?;
        if !output.success {
            return Err(BootstrapError::CommandFailed {
                step: "resolve login home",
                stderr: output.stderr,
            });
        }
        let home = output.stdout.trim_end_matches(['\r', '\n']).to_owned();
        remote_state_root(&home)?;
        Ok(home)
    }
}

impl ServerTransport for SshServerTransport<'_> {
    async fn exec(&self, command: &str) -> Result<CommandOutput, BootstrapError> {
        let output = self
            .control
            .exec_with_stdin(
                &format!("{DEPLOYMENT_SHELL} -s"),
                format!("{START_SCRIPT}\n{command}\n").as_bytes(),
                EXEC_TIMEOUT,
                EXEC_MAX_OUTPUT,
            )
            .await
            .map_err(|error| BootstrapError::Remote(error.to_string()))?;
        if output.truncated {
            return Err(BootstrapError::Remote(
                "deployment output exceeded limit".into(),
            ));
        }
        if output.timed_out {
            return Err(BootstrapError::Remote(format!(
                "remote command timed out: {command}"
            )));
        }
        let success = output.exit_status == Some(0)
            && !output.rejected
            && !output.cancelled
            && !output.timed_out;
        let stdout = output.stdout_text();
        let stdout = match stdout.split_once(START_MARKER) {
            Some((_, body)) => body.to_owned(),
            None if !success => String::new(),
            None => {
                return Err(BootstrapError::Remote(
                    "deployment output marker missing".into(),
                ));
            }
        };
        Ok(CommandOutput {
            success,
            stdout,
            stderr: output.stderr_text(),
        })
    }

    async fn upload(&self, path: &str, bytes: &[u8]) -> Result<(), BootstrapError> {
        let sftp = self
            .control
            .sftp()
            .await
            .map_err(|error| BootstrapError::Remote(error.to_string()))?;
        let mut file = sftp
            .create(path)
            .await
            .map_err(|error| BootstrapError::Remote(format!("create {path}: {error}")))?;
        file.write_all(bytes)
            .await
            .map_err(|error| BootstrapError::Remote(format!("write {path}: {error}")))?;
        file.flush()
            .await
            .map_err(|error| BootstrapError::Remote(format!("flush {path}: {error}")))?;
        // Wait for CLOSE before trying to execute the staging file. Dropping
        // the SFTP handle only schedules a close and can race with --info.
        file.shutdown()
            .await
            .map_err(|error| BootstrapError::Remote(format!("close {path}: {error}")))
    }
}

/// Failure of one bootstrap step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootstrapError {
    InvalidHome(String),
    InvalidVersion(String),
    UnsupportedPlatform {
        os: String,
        arch: String,
    },
    TargetMismatch {
        expected: ServerTarget,
        detected: ServerTarget,
    },
    Remote(String),
    CommandFailed {
        step: &'static str,
        stderr: String,
    },
    InvalidInfo {
        message: String,
    },
    ServerInfoMismatch {
        message: String,
    },
    ChecksumMismatch {
        expected: String,
        actual: String,
    },
}

impl fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHome(home) => write!(f, "invalid remote home path: {home}"),
            Self::InvalidVersion(version) => write!(f, "invalid server version: {version}"),
            Self::UnsupportedPlatform { os, arch } => {
                write!(f, "remote platform {os}/{arch} has no cobdeck-server build")
            }
            Self::TargetMismatch { expected, detected } => write!(
                f,
                "bundled server targets {} ({}), remote host is {} ({})",
                expected.rust_target(),
                expected.os(),
                detected.rust_target(),
                detected.os()
            ),
            Self::Remote(message) => write!(f, "remote error: {message}"),
            Self::CommandFailed { step, stderr } => {
                if stderr.trim().is_empty() {
                    write!(f, "remote command failed during {step}")
                } else {
                    write!(f, "remote command failed during {step}: {}", stderr.trim())
                }
            }
            Self::InvalidInfo { message } => write!(f, "invalid server --info output: {message}"),
            Self::ServerInfoMismatch { message } => {
                write!(f, "remote server does not match this client: {message}")
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "uploaded server checksum mismatch: expected {expected}, got {actual}"
            ),
        }
    }
}

impl std::error::Error for BootstrapError {}

/// Result of a successful [`ensure_server`] call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInstall {
    pub target: ServerTarget,
    /// `~/.cobdeck` on the remote host, as an absolute path.
    pub state_root: String,
    /// Versioned binary path, e.g. `/home/user/.cobdeck/cobdeck-server-v0.2.4`.
    pub binary_path: String,
    pub sha256: String,
    /// True when the binary was uploaded in this call.
    pub uploaded: bool,
    /// Description reported by the installed binary's `--info`.
    pub info: ServerInfo,
}

/// File name of a versioned server binary, e.g. `cobdeck-server-v0.2.4`.
pub fn server_binary_name(version: &str) -> String {
    format!("{SLUG}-server-v{version}")
}

/// POSIX single-quote escaping. The result is always quoted so generated
/// commands remain parseable even for paths without special characters.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Absolute `~/.cobdeck` path for the remote login directory.
pub fn remote_state_root(home: &str) -> Result<String, BootstrapError> {
    if !home.starts_with('/') || home.contains('\0') || home.contains('\n') || home.contains('\r') {
        return Err(BootstrapError::InvalidHome(home.to_string()));
    }
    let trimmed = home.trim_end_matches('/');
    if trimmed.is_empty() {
        Ok(format!("/{HIDDEN_DIR}"))
    } else {
        Ok(format!("{trimmed}/{HIDDEN_DIR}"))
    }
}

/// Remote path of the versioned binary for `home` and `version`.
pub fn remote_binary_path(home: &str, version: &str) -> Result<String, BootstrapError> {
    validate_version(version)?;
    let root = remote_state_root(home)?;
    Ok(format!("{root}/{}", server_binary_name(version)))
}

fn validate_version(version: &str) -> Result<(), BootstrapError> {
    if version.is_empty()
        || !version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
    {
        return Err(BootstrapError::InvalidVersion(version.to_string()));
    }
    Ok(())
}

pub fn probe_target_command() -> &'static str {
    "uname -s; uname -m"
}

pub fn prepare_root_command(state_root: &str) -> String {
    let root = shell_quote(state_root);
    format!("umask 077 && mkdir -p {root} && chmod 700 {root}")
}

pub fn remote_hash_command(path: &str) -> String {
    let path = shell_quote(path);
    format!(
        "if [ -x {path} ]; then {{ sha256sum < {path} || shasum -a 256 < {path}; }} 2>/dev/null; fi"
    )
}

pub fn finalize_upload_command(temp_path: &str, final_path: &str) -> String {
    format!(
        "chmod 700 {} && [ ! -d {} ] && mv -f {} {}",
        shell_quote(temp_path),
        shell_quote(final_path),
        shell_quote(temp_path),
        shell_quote(final_path)
    )
}

pub fn cleanup_upload_command(temp_path: &str) -> String {
    format!("rm -f {}", shell_quote(temp_path))
}

pub fn info_command(binary_path: &str) -> String {
    format!("{} --info", shell_quote(binary_path))
}

// SSH exec still goes through the login shell. Give it only a simple
// invocation, keeping all control operators and expansions inside /bin/sh.
fn attach_command(script: &str, paths: &[&str]) -> String {
    // csh expands history even inside quotes, and fish interprets
    // backslashes differently. Decode unusual paths only in the inner sh.
    let encode = paths.iter().any(|path| path.contains(['!', '\\', '\'']));
    let mut body = String::new();
    if encode {
        body.push_str("set --");
        for index in 1..=paths.len() {
            body.push_str(&format!(r#" "$(printf "%b" "${index}")""#));
        }
        body.push_str("; ");
    }
    body.push_str(script);
    let mut command = format!("{DEPLOYMENT_SHELL} -c {} sh", shell_quote(&body));
    for path in paths {
        command.push(' ');
        if encode {
            use std::fmt::Write;
            command.push('\'');
            for byte in path.bytes() {
                write!(command, "\\0{byte:03o}").unwrap();
            }
            command.push('\'');
        } else {
            command.push_str(&shell_quote(path));
        }
    }
    command
}

/// Command for `SSH exec` that attaches the protocol over stdio.
///
/// `--attach` bridges the exec stream to the persistent daemon, starting one
/// detached when none is listening, so sessions outlive a client connection.
pub fn launch_stdio_command(binary_path: &str, state_root: &str) -> String {
    launch_stdio_command_with_ttl(binary_path, state_root, None)
}

/// Like [`launch_stdio_command`], optionally forwarding the detached-session
/// idle TTL used when this call starts a fresh daemon.
pub fn launch_stdio_command_with_ttl(
    binary_path: &str,
    state_root: &str,
    session_idle_ttl_secs: Option<u64>,
) -> String {
    launch_command(
        binary_path,
        state_root,
        session_idle_ttl_secs,
        "",
        cob_server_protocol::RuntimeRole::Combined,
    )
}

fn launch_command(
    binary_path: &str,
    state_root: &str,
    session_idle_ttl_secs: Option<u64>,
    prefix: &str,
    role: cob_server_protocol::RuntimeRole,
) -> String {
    let ttl = session_idle_ttl_secs
        .map(|secs| format!(" --session-idle-ttl-seconds {secs}"))
        .unwrap_or_default();
    attach_command(
        &format!(
            r#"{prefix}exec "$1" {} --state-dir "$2"{ttl}"#,
            role.attach_flag()
        ),
        &[binary_path, state_root],
    )
}

impl ServerInstall {
    /// `SSH exec` command that bridges this installed server's daemon to stdio.
    pub fn launch_stdio_command(&self) -> String {
        launch_stdio_command(&self.binary_path, &self.state_root)
    }

    /// `SSH exec` command that also forwards a detached-session idle TTL.
    pub fn launch_stdio_command_with_ttl(&self, session_idle_ttl_secs: Option<u64>) -> String {
        launch_stdio_command_with_ttl(&self.binary_path, &self.state_root, session_idle_ttl_secs)
    }
}

/// Deadline for opening the long-lived server stdio channel.
const LAUNCH_STREAM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Open the bidirectional `SSH exec` stream that carries the framed server
/// protocol over stdio. The caller performs the `hello`/`welcome` handshake on
/// the returned stream (for example with `cob-server-client`).
pub async fn open_stdio_stream(
    control: &SshControl,
    install: &ServerInstall,
) -> Result<cob_ssh::ExecStream, BootstrapError> {
    open_stdio_stream_with_ttl(control, install, None).await
}

/// Like [`open_stdio_stream`], forwarding an optional detached-session idle
/// TTL to a daemon started by this attach.
pub async fn open_stdio_stream_with_ttl(
    control: &SshControl,
    install: &ServerInstall,
    session_idle_ttl_secs: Option<u64>,
) -> Result<cob_ssh::ExecStream, BootstrapError> {
    open_role_stream(
        control,
        install,
        session_idle_ttl_secs,
        cob_server_protocol::RuntimeRole::Combined,
    )
    .await
}

/// Both roles use the same verified executable and independent private IPC endpoints.
pub async fn open_role_stream(
    control: &SshControl,
    install: &ServerInstall,
    session_idle_ttl_secs: Option<u64>,
    role: cob_server_protocol::RuntimeRole,
) -> Result<cob_ssh::ExecStream, BootstrapError> {
    let command = launch_command(
        &install.binary_path,
        &install.state_root,
        session_idle_ttl_secs,
        &format!("{START_SCRIPT}; "),
        role,
    );
    let mut stream = control
        .open_exec_stream(&command, LAUNCH_STREAM_TIMEOUT)
        .await
        .map_err(|error| BootstrapError::Remote(format!("server launch failed: {error:#}")))?;
    tokio::time::timeout(LAUNCH_STREAM_TIMEOUT, skip_login_output(&mut stream))
        .await
        .map_err(|_| BootstrapError::Remote("server launch marker timed out".into()))??;
    Ok(stream)
}

async fn skip_login_output(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Result<(), BootstrapError> {
    // Read exactly through the marker. The caller owns every subsequent byte.
    let mut bytes = Vec::new();
    for _ in 0..EXEC_MAX_OUTPUT {
        let byte = reader
            .read_u8()
            .await
            .map_err(|e| BootstrapError::Remote(format!("server launch marker missing: {e}")))?;
        bytes.push(byte);
        if bytes.ends_with(START_MARKER.as_bytes()) {
            return Ok(());
        }
    }
    Err(BootstrapError::Remote("login output exceeded limit".into()))
}

/// SHA-256 of `bytes` as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

/// Parse one line of `sha256sum`/`shasum -a 256` output.
pub fn parse_hash_output(stdout: &str) -> Option<String> {
    let token = stdout.split_whitespace().next()?;
    if token.len() == 64 && token.chars().all(|ch| ch.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

/// Detect the remote target with `uname`.
pub async fn probe_target<T: ServerTransport>(
    transport: &T,
) -> Result<ServerTarget, BootstrapError> {
    let output = transport.exec(probe_target_command()).await?;
    if !output.success {
        return Err(BootstrapError::CommandFailed {
            step: "platform probe",
            stderr: output.stderr,
        });
    }
    let mut lines = output
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let os = lines.next().unwrap_or("");
    let machine = lines.next().unwrap_or("");
    ServerTarget::from_uname(os, machine)
}

/// Run `--info` on the installed binary and check version, protocol and
/// platform.
pub async fn verify_server<T: ServerTransport>(
    transport: &T,
    binary_path: &str,
    version: &str,
    target: ServerTarget,
) -> Result<ServerInfo, BootstrapError> {
    let output = transport.exec(&info_command(binary_path)).await?;
    if !output.success {
        return Err(BootstrapError::CommandFailed {
            step: "server --info",
            stderr: output.stderr,
        });
    }
    let info: ServerInfo = serde_json::from_str(output.stdout.trim()).map_err(|error| {
        BootstrapError::InvalidInfo {
            message: error.to_string(),
        }
    })?;
    if info.server_version != version {
        return Err(BootstrapError::ServerInfoMismatch {
            message: format!(
                "binary reports version {}, expected {version}",
                info.server_version
            ),
        });
    }
    if info.protocol_version != PROTOCOL_VERSION {
        return Err(BootstrapError::ServerInfoMismatch {
            message: format!(
                "binary speaks protocol {}, client speaks {PROTOCOL_VERSION}",
                info.protocol_version
            ),
        });
    }
    if info.platform.os != target.os() || info.platform.arch != target.arch() {
        return Err(BootstrapError::ServerInfoMismatch {
            message: format!(
                "binary is {}/{}, remote host is {}/{}",
                info.platform.os,
                info.platform.arch,
                target.os(),
                target.arch()
            ),
        });
    }
    Ok(info)
}

async fn remote_hash<T: ServerTransport>(
    transport: &T,
    path: &str,
) -> Result<Option<String>, BootstrapError> {
    let output = transport.exec(&remote_hash_command(path)).await?;
    if !output.success {
        return Err(BootstrapError::CommandFailed {
            step: "checksum probe",
            stderr: output.stderr,
        });
    }
    Ok(parse_hash_output(&output.stdout))
}

/// Ensure the versioned server binary exists, is intact and reports a
/// compatible `--info`.
///
/// `binary` is the server build for the detected remote target. When
/// `expected_target` is set the detected target must match it (the desktop
/// embeds one build per target and passes the artifact it selected).
pub async fn ensure_server<T: ServerTransport>(
    transport: &T,
    home: &str,
    version: &str,
    binary: &[u8],
    expected_target: Option<ServerTarget>,
) -> Result<ServerInstall, BootstrapError> {
    let target = probe_target(transport).await?;
    if let Some(expected) = expected_target
        && expected != target
    {
        return Err(BootstrapError::TargetMismatch {
            expected,
            detected: target,
        });
    }
    let state_root = remote_state_root(home)?;
    let binary_path = remote_binary_path(home, version)?;
    let local_hash = sha256_hex(binary);

    if remote_hash(transport, &binary_path).await?.as_deref() == Some(local_hash.as_str()) {
        let info = verify_server(transport, &binary_path, version, target).await?;
        return Ok(ServerInstall {
            target,
            state_root,
            binary_path,
            sha256: local_hash,
            uploaded: false,
            info,
        });
    }

    upload_server(transport, home, version, target, binary, local_hash).await
}

/// Resolve a bundled asset only when the versioned remote executable cannot
/// serve this client. Transport errors must never trigger a replacement.
pub async fn ensure_compatible_server<T: ServerTransport, E: From<BootstrapError>>(
    transport: &T,
    home: &str,
    version: &str,
    load: impl FnOnce(ServerTarget) -> Result<Vec<u8>, E>,
) -> Result<ServerInstall, E> {
    let target = probe_target(transport).await?;
    let state_root = remote_state_root(home)?;
    let binary_path = remote_binary_path(home, version)?;
    if let Some(sha256) = remote_hash(transport, &binary_path).await? {
        match verify_server(transport, &binary_path, version, target).await {
            Ok(info) => {
                return Ok(ServerInstall {
                    target,
                    state_root,
                    binary_path,
                    sha256,
                    uploaded: false,
                    info,
                });
            }
            Err(
                BootstrapError::InvalidInfo { .. }
                | BootstrapError::ServerInfoMismatch { .. }
                | BootstrapError::CommandFailed { .. },
            ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    install_asset(transport, home, version, target, load).await
}

/// Explicit repair over SSH. Never inspect or execute the old binary.
pub async fn reinstall_server<T: ServerTransport, E: From<BootstrapError>>(
    transport: &T,
    home: &str,
    version: &str,
    load: impl FnOnce(ServerTarget) -> Result<Vec<u8>, E>,
) -> Result<ServerInstall, E> {
    let target = probe_target(transport).await?;
    install_asset(transport, home, version, target, load).await
}

async fn install_asset<T: ServerTransport, E: From<BootstrapError>>(
    transport: &T,
    home: &str,
    version: &str,
    target: ServerTarget,
    load: impl FnOnce(ServerTarget) -> Result<Vec<u8>, E>,
) -> Result<ServerInstall, E> {
    let binary = load(target)?;
    Ok(upload_server(
        transport,
        home,
        version,
        target,
        &binary,
        sha256_hex(&binary),
    )
    .await?)
}

async fn upload_server<T: ServerTransport>(
    transport: &T,
    home: &str,
    version: &str,
    target: ServerTarget,
    binary: &[u8],
    local_hash: String,
) -> Result<ServerInstall, BootstrapError> {
    let state_root = remote_state_root(home)?;
    let binary_path = remote_binary_path(home, version)?;
    let root_output = transport.exec(&prepare_root_command(&state_root)).await?;
    if !root_output.success {
        return Err(BootstrapError::CommandFailed {
            step: "state directory setup",
            stderr: root_output.stderr,
        });
    }

    let temp_path = format!(
        "{state_root}/.{}.tmp.{}",
        server_binary_name(version),
        uuid::Uuid::new_v4()
    );
    // Do not replace a working installation with truncated or incompatible
    // bytes. Clean up only the unique staging file, including transport errors.
    let staged = async {
        transport.upload(&temp_path, binary).await?;
        let chmod = transport
            .exec(&format!("chmod 700 {}", shell_quote(&temp_path)))
            .await?;
        if !chmod.success {
            return Err(BootstrapError::CommandFailed {
                step: "prepare executable",
                stderr: chmod.stderr,
            });
        }
        let actual = remote_hash(transport, &temp_path)
            .await?
            .unwrap_or_default();
        if actual != local_hash {
            return Err(BootstrapError::ChecksumMismatch {
                expected: local_hash.clone(),
                actual,
            });
        }
        let info = verify_server(transport, &temp_path, version, target).await?;
        let finalize = transport
            .exec(&finalize_upload_command(&temp_path, &binary_path))
            .await?;
        if !finalize.success {
            return Err(BootstrapError::CommandFailed {
                step: "atomic install",
                stderr: finalize.stderr,
            });
        }
        let installed = remote_hash(transport, &binary_path)
            .await?
            .unwrap_or_default();
        if installed != local_hash {
            return Err(BootstrapError::ChecksumMismatch {
                expected: local_hash.clone(),
                actual: installed,
            });
        }
        Ok(info)
    };
    let info = match staged.await {
        Ok(info) => info,
        Err(error) => {
            let _ = transport.exec(&cleanup_upload_command(&temp_path)).await;
            return Err(error);
        }
    };
    Ok(ServerInstall {
        target,
        state_root,
        binary_path,
        sha256: local_hash,
        uploaded: true,
        info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    fn sample_info(target: ServerTarget, version: &str) -> ServerInfo {
        ServerInfo {
            server_version: version.to_string(),
            protocol_version: PROTOCOL_VERSION,
            platform: cob_server_protocol::PlatformInfo {
                os: target.os().to_string(),
                arch: target.arch().to_string(),
            },
            capabilities: vec!["health".into(), "echo".into()],
        }
    }

    /// In-memory POSIX-shell subset used by the bootstrap flow.
    struct FakeHost {
        target: ServerTarget,
        os: String,
        arch: String,
        files: RefCell<HashMap<String, Vec<u8>>>,
        executable: RefCell<HashMap<String, bool>>,
        commands: RefCell<Vec<String>>,
        uploads: RefCell<usize>,
        info_override: RefCell<Option<ServerInfo>>,
        fail_upload: RefCell<bool>,
    }

    impl FakeHost {
        fn new(target: ServerTarget) -> Self {
            let (os, arch) = match target {
                ServerTarget::LinuxX86_64 => ("Linux", "x86_64"),
                ServerTarget::LinuxAarch64 => ("Linux", "aarch64"),
                ServerTarget::MacosX86_64 => ("Darwin", "x86_64"),
                ServerTarget::MacosAarch64 => ("Darwin", "arm64"),
            };
            Self {
                target,
                os: os.into(),
                arch: arch.into(),
                files: RefCell::new(HashMap::new()),
                executable: RefCell::new(HashMap::new()),
                commands: RefCell::new(Vec::new()),
                uploads: RefCell::new(0),
                info_override: RefCell::new(None),
                fail_upload: RefCell::new(false),
            }
        }

        fn insert_binary(&self, path: &str, bytes: &[u8], executable: bool) {
            self.files
                .borrow_mut()
                .insert(path.to_string(), bytes.to_vec());
            self.executable
                .borrow_mut()
                .insert(path.to_string(), executable);
        }
    }

    impl ServerTransport for FakeHost {
        async fn exec(&self, command: &str) -> Result<CommandOutput, BootstrapError> {
            self.commands.borrow_mut().push(command.to_string());
            if command == probe_target_command() {
                return Ok(CommandOutput {
                    success: true,
                    stdout: format!("{}\n{}\n", self.os, self.arch),
                    stderr: String::new(),
                });
            }
            let words = quoted_words(command);
            if command.starts_with("umask 077 && mkdir -p") {
                return Ok(CommandOutput {
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            if command.starts_with("if [ -x") && command.contains("sha256sum") {
                let path = words.first().cloned().unwrap_or_default();
                let executable = *self.executable.borrow().get(&path).unwrap_or(&false);
                if !executable {
                    return Ok(CommandOutput {
                        success: true,
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                let bytes = self.files.borrow().get(&path).cloned();
                let stdout = match bytes {
                    Some(bytes) => format!("{}  {path}\n", sha256_hex(&bytes)),
                    None => String::new(),
                };
                return Ok(CommandOutput {
                    success: true,
                    stdout,
                    stderr: String::new(),
                });
            }
            if command.starts_with("chmod 700") && !command.contains("mv -f") {
                self.executable.borrow_mut().insert(words[0].clone(), true);
                return Ok(CommandOutput {
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            if command.starts_with("chmod 700") && command.contains("mv -f") {
                let (Some(temp), Some(final_path)) = (words.first(), words.last()) else {
                    return Err(BootstrapError::Remote(format!(
                        "fake cannot parse finalize: {command}"
                    )));
                };
                let Some(bytes) = self.files.borrow_mut().remove(temp) else {
                    return Ok(CommandOutput {
                        success: false,
                        stdout: String::new(),
                        stderr: "mv: cannot stat temp".into(),
                    });
                };
                self.executable.borrow_mut().remove(temp);
                self.files.borrow_mut().insert(final_path.clone(), bytes);
                self.executable
                    .borrow_mut()
                    .insert(final_path.clone(), true);
                return Ok(CommandOutput {
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            if command.starts_with("rm -f") {
                if let Some(path) = words.first() {
                    self.files.borrow_mut().remove(path);
                    self.executable.borrow_mut().remove(path);
                }
                return Ok(CommandOutput {
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            if command.ends_with(" --info") {
                let Some(path) = words.first() else {
                    return Err(BootstrapError::Remote(format!(
                        "bad info command: {command}"
                    )));
                };
                if !self.files.borrow().contains_key(path) {
                    return Ok(CommandOutput {
                        success: false,
                        stdout: String::new(),
                        stderr: "not found".into(),
                    });
                }
                let info = self
                    .info_override
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| sample_info(self.target, "0.2.4"));
                return Ok(CommandOutput {
                    success: true,
                    stdout: format!("{}\n", serde_json::to_string(&info).unwrap()),
                    stderr: String::new(),
                });
            }
            Err(BootstrapError::Remote(format!(
                "fake host does not understand: {command}"
            )))
        }

        async fn upload(&self, path: &str, bytes: &[u8]) -> Result<(), BootstrapError> {
            *self.uploads.borrow_mut() += 1;
            if *self.fail_upload.borrow() {
                return Err(BootstrapError::Remote("upload failed".into()));
            }
            self.insert_binary(path, bytes, false);
            Ok(())
        }
    }

    /// Extract POSIX single-quoted tokens from generated commands.
    fn quoted_words(command: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut chars = command.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\'' {
                continue;
            }
            let mut word = String::new();
            while let Some(next) = chars.next() {
                if next == '\'' {
                    if chars.peek() == Some(&'\\') {
                        // The sequence '\'' closes the quote, inserts a literal
                        // quote and reopens it.
                        let mut lookahead = chars.clone();
                        lookahead.next();
                        if lookahead.next() == Some('\'') {
                            chars.next();
                            chars.next();
                            if chars.peek() == Some(&'\'') {
                                chars.next();
                            }
                            word.push('\'');
                            continue;
                        }
                    }
                    break;
                }
                word.push(next);
            }
            words.push(word);
        }
        words
    }

    const BINARY: &[u8] = b"fake-cobdeck-server-binary";
    const VERSION: &str = "0.2.4";

    #[tokio::test]
    async fn fresh_host_uploads_atomically_and_verifies() {
        let host = FakeHost::new(ServerTarget::LinuxX86_64);
        let install = ensure_server(
            &host,
            "/home/tester",
            VERSION,
            BINARY,
            Some(ServerTarget::LinuxX86_64),
        )
        .await
        .unwrap();
        assert!(install.uploaded);
        assert_eq!(install.target, ServerTarget::LinuxX86_64);
        assert_eq!(install.state_root, "/home/tester/.cobdeck");
        assert_eq!(
            install.binary_path,
            "/home/tester/.cobdeck/cobdeck-server-v0.2.4"
        );
        assert_eq!(install.sha256, sha256_hex(BINARY));
        assert_eq!(install.info.server_version, VERSION);
        assert_eq!(*host.uploads.borrow(), 1);
        let files = host.files.borrow();
        assert_eq!(files.get(&install.binary_path).unwrap(), BINARY);
        assert_eq!(files.len(), 1, "temp file must be renamed, not left behind");
    }

    #[tokio::test]
    async fn matching_installed_binary_is_reused_without_upload() {
        let host = FakeHost::new(ServerTarget::LinuxX86_64);
        let first = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap();
        assert!(first.uploaded);

        let second = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap();
        assert!(!second.uploaded);
        assert_eq!(*host.uploads.borrow(), 1, "second call must not upload");
        assert_eq!(first.binary_path, second.binary_path);
    }

    #[tokio::test]
    async fn repair_overwrites_even_a_compatible_server_and_preserves_it_on_failure() {
        let target = ServerTarget::LinuxX86_64;
        let host = FakeHost::new(target);
        let first = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap();
        let repair = || {
            reinstall_server(&host, "/home/tester", VERSION, |detected| {
                assert_eq!(detected, target);
                Ok::<_, BootstrapError>(b"replacement".to_vec())
            })
        };
        *host.fail_upload.borrow_mut() = true;
        assert!(repair().await.is_err());
        assert_eq!(host.files.borrow().len(), 1);
        assert_eq!(host.files.borrow()[&first.binary_path], BINARY);
        *host.fail_upload.borrow_mut() = false;
        let installed = repair().await.unwrap();
        assert!(installed.uploaded);
        assert_eq!(installed.binary_path, first.binary_path);
        assert_eq!(host.files.borrow()[&first.binary_path], b"replacement");
    }

    #[tokio::test]
    async fn desktop_deploys_once_then_reuses_without_local_assets() {
        for target in [
            ServerTarget::LinuxX86_64,
            ServerTarget::LinuxAarch64,
            ServerTarget::MacosX86_64,
            ServerTarget::MacosAarch64,
        ] {
            let host = FakeHost::new(target);
            let first = ensure_compatible_server(&host, "/home/tester", VERSION, |detected| {
                assert_eq!(detected, target);
                Ok::<_, BootstrapError>(BINARY.to_vec())
            })
            .await
            .unwrap();
            assert!(first.uploaded);
            let second = ensure_compatible_server(
                &host,
                "/home/tester",
                VERSION,
                |_| -> Result<_, BootstrapError> { panic!("unexpected asset read") },
            )
            .await
            .unwrap();
            assert!(!second.uploaded);
            assert_eq!(second.sha256, first.sha256);
            assert_eq!(*host.uploads.borrow(), 1);
            *host.info_override.borrow_mut() = Some(sample_info(target, "old"));
            let replaced = ensure_compatible_server(&host, "/home/tester", VERSION, |_| {
                host.info_override.borrow_mut().take();
                Ok::<_, BootstrapError>(BINARY.to_vec())
            })
            .await
            .unwrap();
            assert!(replaced.uploaded);
        }
    }

    #[tokio::test]
    async fn checksum_mismatch_triggers_reupload() {
        let host = FakeHost::new(ServerTarget::LinuxAarch64);
        let path = "/home/tester/.cobdeck/cobdeck-server-v0.2.4";
        host.insert_binary(path, b"old corrupted binary", true);

        let install = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap();
        assert!(install.uploaded);
        assert_eq!(install.target, ServerTarget::LinuxAarch64);
        assert_eq!(*host.uploads.borrow(), 1);
        assert_eq!(host.files.borrow().get(path).unwrap(), BINARY);
    }

    #[tokio::test]
    async fn macos_uname_names_are_mapped() {
        let host = FakeHost::new(ServerTarget::MacosAarch64);
        let install = ensure_server(
            &host,
            "/Users/tester/",
            VERSION,
            BINARY,
            Some(ServerTarget::MacosAarch64),
        )
        .await
        .unwrap();
        assert_eq!(install.state_root, "/Users/tester/.cobdeck");
        assert_eq!(install.target, ServerTarget::MacosAarch64);
        assert_eq!(
            install.binary_path,
            "/Users/tester/.cobdeck/cobdeck-server-v0.2.4"
        );
    }

    #[tokio::test]
    async fn unsupported_platform_and_target_mismatch_fail_before_upload() {
        let mut host = FakeHost::new(ServerTarget::LinuxX86_64);
        host.os = "SunOS".into();
        let error = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap_err();
        assert!(matches!(error, BootstrapError::UnsupportedPlatform { .. }));
        assert_eq!(*host.uploads.borrow(), 0);

        let host = FakeHost::new(ServerTarget::LinuxX86_64);
        let error = ensure_server(
            &host,
            "/home/tester",
            VERSION,
            BINARY,
            Some(ServerTarget::LinuxAarch64),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error,
            BootstrapError::TargetMismatch {
                expected: ServerTarget::LinuxAarch64,
                detected: ServerTarget::LinuxX86_64,
            }
        );
        assert_eq!(*host.uploads.borrow(), 0);
    }

    #[tokio::test]
    async fn incompatible_info_on_matching_binary_is_reported() {
        let host = FakeHost::new(ServerTarget::LinuxX86_64);
        let path = "/home/tester/.cobdeck/cobdeck-server-v0.2.4";
        host.insert_binary(path, BINARY, true);
        *host.info_override.borrow_mut() = Some(sample_info(ServerTarget::LinuxX86_64, "0.1.0"));
        let error = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap_err();
        assert!(matches!(error, BootstrapError::ServerInfoMismatch { .. }));
        assert_eq!(*host.uploads.borrow(), 0);
    }

    #[tokio::test]
    async fn banner_is_bounded_and_protocol_bytes_are_untouched() {
        let mut data = &b"\xffcsh welcome\r\nno newlineCOBDECK_OUTPUT_V1:\x00\x01hello"[..];
        skip_login_output(&mut data).await.unwrap();
        assert_eq!(data, b"\x00\x01hello");
        assert!(skip_login_output(&mut &b"missing"[..]).await.is_err());
        let too_long = vec![b'x'; EXEC_MAX_OUTPUT + 1];
        assert!(skip_login_output(&mut too_long.as_slice()).await.is_err());
    }

    #[tokio::test]
    async fn invalid_staged_version_keeps_old_install_and_retry_succeeds() {
        let target = ServerTarget::LinuxX86_64;
        let host = FakeHost::new(target);
        let path = remote_binary_path("/home/tester", VERSION).unwrap();
        host.insert_binary(&path, b"old", true);
        *host.info_override.borrow_mut() = Some(sample_info(target, "wrong"));
        let err = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap_err();
        assert!(matches!(err, BootstrapError::ServerInfoMismatch { .. }));
        assert_eq!(host.files.borrow().len(), 1);
        assert_eq!(host.files.borrow()[&path], b"old");
        host.info_override.borrow_mut().take();
        assert!(
            ensure_server(&host, "/home/tester", VERSION, BINARY, None)
                .await
                .unwrap()
                .uploaded
        );
    }

    #[tokio::test]
    async fn failed_upload_is_cleaned_up() {
        let host = FakeHost::new(ServerTarget::LinuxX86_64);
        *host.fail_upload.borrow_mut() = true;
        let error = ensure_server(&host, "/home/tester", VERSION, BINARY, None)
            .await
            .unwrap_err();
        assert!(matches!(error, BootstrapError::Remote(_)));
        assert!(host.files.borrow().is_empty());
    }

    #[test]
    fn deployment_commands_run_in_available_login_shells() {
        use std::process::Command;
        for name in ["sh", "bash", "dash", "zsh", "csh", "tcsh", "fish", "ksh"] {
            let shell = if cfg!(windows) {
                format!(r"C:\Program Files\Git\usr\bin\{name}.exe")
            } else {
                name.to_owned()
            };
            let run = |cmd: &str, script: Option<&str>| {
                use std::io::Write;
                use std::process::Stdio;
                let mut child = Command::new(&shell);
                if cfg!(windows) {
                    child.env("PATH", r"C:\Program Files\Git\usr\bin");
                }
                let mut process = child
                    .args(["-c", cmd])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;
                if let Some(script) = script {
                    writeln!(process.stdin.take().unwrap(), "{script}")?;
                }
                process.wait_with_output()
            };
            if matches!(run("exit 0", None), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            eprintln!("testing {shell}");
            let check = |cmd: &str| {
                let out = if cmd.starts_with(DEPLOYMENT_SHELL) {
                    run(cmd, None)
                } else {
                    run(&format!("{DEPLOYMENT_SHELL} -s"), Some(cmd))
                }
                .unwrap();
                assert!(out.status.success(), "{shell}: {cmd}: {out:?}");
                String::from_utf8(out.stdout).unwrap()
            };
            assert_eq!(check(probe_target_command()).lines().count(), 2);
            let dir = format!("test-shell-{} it's ! $x", uuid::Uuid::new_v4());
            let temp = format!("{dir}/upload");
            let path = format!("{dir}/server");
            check(&prepare_root_command(&dir));
            assert!(check(&remote_hash_command(&path)).is_empty());
            let stub = b"#!/bin/sh\nprintf '%s\\n' \"$@\"\n";
            std::fs::write(&temp, stub).unwrap();
            check(&finalize_upload_command(&temp, &path));
            assert_eq!(
                parse_hash_output(&check(&remote_hash_command(&path))),
                Some(sha256_hex(stub))
            );
            assert_eq!(check(&info_command(&path)).trim(), "--info");
            assert_eq!(
                check(&launch_stdio_command_with_ttl(&path, &dir, Some(42))),
                format!("--attach\n--state-dir\n{dir}\n--session-idle-ttl-seconds\n42\n")
            );
            check(&cleanup_upload_command(&path));
            std::fs::remove_dir(dir).unwrap();
        }
    }

    #[test]
    fn command_builders_quote_paths_with_spaces_and_quotes() {
        let root = remote_state_root("/home/it's me").unwrap();
        assert_eq!(root, "/home/it's me/.cobdeck");
        let command = prepare_root_command(&root);
        assert!(
            command.contains("'\\''"),
            "single quote must be escaped: {command}"
        );
        let launch = launch_stdio_command(&format!("{root}/cobdeck-server-v0.2.4"), &root);
        assert!(launch.starts_with(DEPLOYMENT_SHELL));
        assert!(launch.contains(r#"exec "$1" --attach --state-dir "$2""#));
        assert!(!launch.contains("it's me"));
        assert!(
            !launch.contains("--stdio"),
            "launch must use the persistent daemon"
        );
        assert_eq!(
            quoted_words(&command),
            vec![
                "/home/it's me/.cobdeck".to_string(),
                "/home/it's me/.cobdeck".to_string()
            ]
        );
    }

    #[test]
    fn home_and_version_validation() {
        assert_eq!(remote_state_root("/").unwrap(), "/.cobdeck");
        assert_eq!(
            remote_state_root("/home/user/").unwrap(),
            "/home/user/.cobdeck"
        );
        assert!(matches!(
            remote_state_root("relative/path"),
            Err(BootstrapError::InvalidHome(_))
        ));
        assert!(matches!(
            remote_binary_path("/home/user", "../0.2.4"),
            Err(BootstrapError::InvalidVersion(_))
        ));
        assert_eq!(
            remote_binary_path("/home/user", "1.2.0-rc.1+build").unwrap(),
            "/home/user/.cobdeck/cobdeck-server-v1.2.0-rc.1+build"
        );
    }

    #[test]
    fn hash_parsing_accepts_gnu_and_bsd_formats() {
        let hex = sha256_hex(b"abc");
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            parse_hash_output(&format!("{hex}  /tmp/file\n")),
            Some(hex.clone())
        );
        assert_eq!(parse_hash_output("not-a-hash /tmp/file\n"), None);
        assert_eq!(parse_hash_output(""), None);
    }
}
