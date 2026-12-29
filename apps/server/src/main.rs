//! `cobdeck-server`: local and remote workspace server for CobDeck.
//!
//! Modes:
//!   --local          desktop-owned IPC server, exits on parent stdin EOF
//!   --stdio          serve the protocol on stdin/stdout (standalone process)
//!   --daemon         run a persistent daemon holding the shared workspace core
//!   --attach         bridge stdin/stdout to a daemon, starting one when absent
//!   --info           print a one-line JSON description and exit
//!   --version        print the version and exit
//!   --state-dir DIR  override the state root (default `~/.cobdeck`)
//!   --heartbeat-ms N override the heartbeat interval (default 15000)
//!   --upload-progress-ms N  minimum interval between upload progress events
//!                           in ms (0 = every advancing chunk; default 100)
//!   --download-progress-ms N  minimum interval between download progress
//!                             events in ms (0 = every advancing chunk;
//!                             default 100)
//!   --transfer-progress-log-limit N  maximum retained upload/download
//!                                    progress snapshots per workspace log
//!                                    (must be > 0; default 32)
//!   --transfer-lifecycle-log-limit N  maximum retained upload/download
//!                                     lifecycle events per workspace log
//!                                     (must be > 0; default 64)
//!   --session-idle-ttl-seconds N   reclaim detached sessions idle for at
//!                                  least N seconds (0 = disabled; default 7 days)

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use cob_server_core::Core;
use cob_server_protocol::RuntimeRole;
use cob_server_protocol::{
    DEFAULT_HEARTBEAT_INTERVAL_MS, ErrorCode, ProtocolError, ServerMessage, write_message,
};
use cobdeck_server::state::{LockError, ServerLock, StateLayout};
use cobdeck_server::{ServerConfig, server_host_home, transport};

mod local;

const USAGE: &str = "\
cobdeck-server — workspace server for CobDeck

USAGE:
    cobdeck-server --local --state-dir DESKTOP_STATE_DIR
    cobdeck-server --stdio [--state-dir PATH] [--heartbeat-ms N]
                   [--upload-progress-ms N] [--download-progress-ms N]
                   [--transfer-progress-log-limit N]
                   [--transfer-lifecycle-log-limit N]
                   [--session-idle-ttl-seconds N]
    cobdeck-server --daemon [--state-dir PATH] [--heartbeat-ms N]
                    [--upload-progress-ms N] [--download-progress-ms N]
                    [--transfer-progress-log-limit N]
                    [--transfer-lifecycle-log-limit N]
                    [--session-idle-ttl-seconds N]
    cobdeck-server --attach [--state-dir PATH] [--heartbeat-ms N]
                    [--upload-progress-ms N] [--download-progress-ms N]
                    [--transfer-progress-log-limit N]
                    [--transfer-lifecycle-log-limit N]
                    [--session-idle-ttl-seconds N]
    cobdeck-server --info
    cobdeck-server --version

MODES:
    --local                        run private IPC until the launching desktop closes stdin
    --stdio                        serve one protocol connection on stdin/stdout
    --daemon                       run a persistent local daemon sharing one workspace core
    --session-host                 own PTYs, agent conversations and workspace layouts
    --service                      replaceable files, search and Git process
    --attach-session-host           connect to or launch the session host
    --attach-service                connect to or launch the workspace service
    --attach                       bridge stdin/stdout to a daemon, starting one when absent

OPTIONS:
    --upload-progress-ms N         upload progress throttle in ms (0 = every chunk, default 100)
    --download-progress-ms N       download progress throttle in ms (0 = every chunk, default 100)
    --transfer-progress-log-limit N  retained progress snapshots per workspace log (> 0, default 32)
    --transfer-lifecycle-log-limit N retained lifecycle events per workspace log (> 0, default 64)
    --session-idle-ttl-seconds N   reclaim detached sessions idle for at least N seconds (0 = disabled, default 604800)
";

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Local,
    Stdio,
    Daemon,
    Attach,
    Info,
    Version,
    Help,
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    role: RuntimeRole,
    mode: Mode,
    state_dir: Option<PathBuf>,
    heartbeat_ms: Option<u64>,
    upload_progress_ms: Option<u64>,
    download_progress_ms: Option<u64>,
    transfer_progress_log_limit: Option<usize>,
    transfer_lifecycle_log_limit: Option<usize>,
    session_idle_ttl_secs: Option<u64>,
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_u64_flag(flag: &str, value: Option<String>) -> Result<u64, String> {
    let value = value.ok_or_else(|| format!("{flag} needs a number"))?;
    value
        .parse::<u64>()
        .map_err(|_| format!("invalid {flag} value: {value}"))
}

fn parse_args_from<I>(args: I) -> Result<Args, String>
where
    I: IntoIterator<Item = String>,
{
    let mut role = RuntimeRole::Combined;
    let mut mode = None;
    let mut state_dir = None;
    let mut heartbeat_ms = None;
    let mut upload_progress_ms = None;
    let mut download_progress_ms = None;
    let mut transfer_progress_log_limit = None;
    let mut transfer_lifecycle_log_limit = None;
    let mut session_idle_ttl_secs = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--local" => set_mode(&mut mode, Mode::Local)?,
            "--stdio" => set_mode(&mut mode, Mode::Stdio)?,
            "--daemon" => set_mode(&mut mode, Mode::Daemon)?,
            "--session-host" | "--attach-session-host" | "--service" | "--attach-service" => {
                role = if arg.ends_with("session-host") {
                    RuntimeRole::SessionHost
                } else {
                    RuntimeRole::Service
                };
                set_mode(
                    &mut mode,
                    if arg.starts_with("--attach-") {
                        Mode::Attach
                    } else {
                        Mode::Daemon
                    },
                )?;
            }
            "--attach" => set_mode(&mut mode, Mode::Attach)?,
            "--info" => set_mode(&mut mode, Mode::Info)?,
            "--version" => set_mode(&mut mode, Mode::Version)?,
            "--help" | "-h" => set_mode(&mut mode, Mode::Help)?,
            "--state-dir" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--state-dir needs a path".to_string())?;
                state_dir = Some(PathBuf::from(value));
            }
            "--heartbeat-ms" => {
                let parsed = parse_u64_flag("--heartbeat-ms", iter.next())?;
                if parsed == 0 {
                    return Err("--heartbeat-ms must be greater than zero".to_string());
                }
                heartbeat_ms = Some(parsed);
            }
            "--upload-progress-ms" => {
                upload_progress_ms = Some(parse_u64_flag("--upload-progress-ms", iter.next())?);
            }
            "--download-progress-ms" => {
                download_progress_ms = Some(parse_u64_flag("--download-progress-ms", iter.next())?);
            }
            "--transfer-progress-log-limit" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--transfer-progress-log-limit needs a number".to_string())?;
                let parsed = value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --transfer-progress-log-limit value: {value}"))?;
                if parsed == 0 {
                    return Err(
                        "--transfer-progress-log-limit must be greater than zero".to_string()
                    );
                }
                transfer_progress_log_limit = Some(parsed);
            }
            "--transfer-lifecycle-log-limit" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--transfer-lifecycle-log-limit needs a number".to_string())?;
                let parsed = value.parse::<usize>().map_err(|_| {
                    format!("invalid --transfer-lifecycle-log-limit value: {value}")
                })?;
                if parsed == 0 {
                    return Err(
                        "--transfer-lifecycle-log-limit must be greater than zero".to_string()
                    );
                }
                transfer_lifecycle_log_limit = Some(parsed);
            }
            "--session-idle-ttl-seconds" => {
                session_idle_ttl_secs =
                    Some(parse_u64_flag("--session-idle-ttl-seconds", iter.next())?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if mode == Some(Mode::Local) && state_dir.as_ref().is_none_or(|p| p.as_os_str().is_empty()) {
        return Err("--local requires --state-dir DESKTOP_STATE_DIR".into());
    }
    Ok(Args {
        role,
        mode: mode.unwrap_or(Mode::Help),
        state_dir,
        heartbeat_ms,
        upload_progress_ms,
        download_progress_ms,
        transfer_progress_log_limit,
        transfer_lifecycle_log_limit,
        session_idle_ttl_secs,
    })
}

fn set_mode(slot: &mut Option<Mode>, mode: Mode) -> Result<(), String> {
    if slot.is_some() {
        return Err(
            "choose exactly one of --local, --stdio, --daemon, --attach, --info or --version"
                .to_string(),
        );
    }
    *slot = Some(mode);
    Ok(())
}

fn main() -> ExitCode {
    let _ = env_logger::try_init();
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("cobdeck-server: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match args.mode {
        Mode::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Mode::Version => {
            println!("cobdeck-server {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Mode::Info => match serde_json::to_string(&ServerConfig::new().info()) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("cobdeck-server: failed to encode info: {error}");
                ExitCode::FAILURE
            }
        },
        Mode::Stdio => match serve_stdio(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cobdeck-server: {error}");
                ExitCode::FAILURE
            }
        },
        Mode::Daemon | Mode::Local => match serve_daemon(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cobdeck-server: {error:#}");
                ExitCode::FAILURE
            }
        },
        Mode::Attach => match serve_attach(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cobdeck-server: {error:#}");
                ExitCode::FAILURE
            }
        },
    }
}

fn resolve_layout(args: &Args) -> Result<StateLayout, Box<dyn std::error::Error>> {
    match &args.state_dir {
        Some(root) => Ok(StateLayout::new(root.clone())),
        None => Ok(StateLayout::for_current_user()?),
    }
}

fn heartbeat_interval(args: &Args) -> Duration {
    Duration::from_millis(args.heartbeat_ms.unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_MS))
}

fn server_config(args: &Args) -> ServerConfig {
    let mut config = ServerConfig::new().with_heartbeat_interval(heartbeat_interval(args));
    match args.role {
        RuntimeRole::SessionHost => config
            .capabilities
            .push(cob_server_protocol::CAPABILITY_SESSION_HOST.into()),
        RuntimeRole::Service => config
            .capabilities
            .push(cob_server_protocol::CAPABILITY_SERVICE.into()),
        RuntimeRole::Combined => {}
    }
    if let Some(ttl_secs) = args.session_idle_ttl_secs {
        config = config.with_session_idle_ttl_secs(ttl_secs);
    }
    config
}

fn build_core(args: &Args, layout: &StateLayout) -> Core {
    let mut core = Core::new()
        .with_role(args.role)
        .with_agents_dir(layout.agents_dir())
        .with_home_dir(server_host_home());
    if let Some(ms) = args.upload_progress_ms {
        core = core.with_upload_progress_interval(Duration::from_millis(ms));
    }
    if let Some(ms) = args.download_progress_ms {
        core = core.with_download_progress_interval(Duration::from_millis(ms));
    }
    if let Some(limit) = args.transfer_progress_log_limit {
        core = core.with_transfer_progress_log_limit(limit);
    }
    if let Some(limit) = args.transfer_lifecycle_log_limit {
        core = core.with_transfer_lifecycle_log_limit(limit);
    }
    core
}

fn serve_stdio(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let layout = match &args.state_dir {
        Some(root) => StateLayout::new(root.clone()),
        None => StateLayout::for_current_user()?,
    };
    layout.ensure()?;
    let _lock = match ServerLock::acquire(&layout) {
        Ok(lock) => lock,
        Err(LockError::AlreadyRunning { pid }) => {
            let message = match pid {
                Some(pid) => format!("another server is already running (pid {pid})"),
                None => "another server is already running".to_string(),
            };
            let mut out = io::stdout().lock();
            let _ = write_message(
                &mut out,
                &ServerMessage::Error {
                    error: ProtocolError::new(ErrorCode::AlreadyRunning, message),
                },
            );
            return Err("state directory is locked by another server".into());
        }
        Err(error) => return Err(Box::new(error)),
    };

    let config = server_config(&args);
    transport::drive_connection(
        io::stdin(),
        io::stdout().lock(),
        config,
        std::sync::Arc::new(build_core(&args, &layout).with_session_store(layout.sessions_dir())?),
    )?;
    Ok(())
}

fn serve_daemon(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    if args.mode == Mode::Local {
        let desktop = args.state_dir.as_deref().expect("validated --state-dir");
        let layout = StateLayout::new(desktop.join("local-server"));
        let _lock = ServerLock::acquire(&layout)?;
        local::import_once(desktop, &layout)?;
        transport::run_local(&layout, server_config(&args), build_core(&args, &layout))?;
        return Ok(());
    }
    let layout = resolve_layout(&args)?;
    layout.ensure()?;
    let config = server_config(&args);
    transport::run_daemon(&layout, config, build_core(&args, &layout))?;
    Ok(())
}

fn push_option(args: &mut Vec<OsString>, flag: &str, value: Option<String>) {
    if let Some(value) = value {
        args.push(OsString::from(flag));
        args.push(OsString::from(value));
    }
}

fn daemon_launch_args(args: &Args, layout: &StateLayout) -> Vec<OsString> {
    let mut out = vec![
        OsString::from(args.role.daemon_flag()),
        OsString::from("--state-dir"),
        layout.root().as_os_str().to_os_string(),
    ];
    push_option(
        &mut out,
        "--heartbeat-ms",
        args.heartbeat_ms.map(|value| value.to_string()),
    );
    push_option(
        &mut out,
        "--upload-progress-ms",
        args.upload_progress_ms.map(|value| value.to_string()),
    );
    push_option(
        &mut out,
        "--download-progress-ms",
        args.download_progress_ms.map(|value| value.to_string()),
    );
    push_option(
        &mut out,
        "--transfer-progress-log-limit",
        args.transfer_progress_log_limit
            .map(|value| value.to_string()),
    );
    push_option(
        &mut out,
        "--transfer-lifecycle-log-limit",
        args.transfer_lifecycle_log_limit
            .map(|value| value.to_string()),
    );
    push_option(
        &mut out,
        "--session-idle-ttl-seconds",
        args.session_idle_ttl_secs.map(|value| value.to_string()),
    );
    out
}

fn serve_attach(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let base = resolve_layout(&args)?;
    let layout = match args.role {
        RuntimeRole::Combined => base,
        RuntimeRole::SessionHost => StateLayout::new(base.root().join("host-v1")),
        RuntimeRole::Service => StateLayout::new(base.root().join("service")),
    };
    let program = std::env::current_exe()?;
    let launch = transport::DaemonLaunch::new(program, daemon_launch_args(&args, &layout));
    transport::run_attach(&layout, launch)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args_from(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn parses_transfer_flags_and_keeps_defaults_optional() {
        let defaults = parse(&["--stdio"]).unwrap();
        assert_eq!(defaults.mode, Mode::Stdio);
        assert_eq!(defaults.heartbeat_ms, None);
        assert_eq!(defaults.upload_progress_ms, None);
        assert_eq!(defaults.download_progress_ms, None);
        assert_eq!(defaults.transfer_progress_log_limit, None);
        assert_eq!(defaults.transfer_lifecycle_log_limit, None);

        let parsed = parse(&[
            "--stdio",
            "--state-dir",
            "state",
            "--heartbeat-ms",
            "250",
            "--upload-progress-ms",
            "0",
            "--download-progress-ms",
            "1500",
            "--transfer-progress-log-limit",
            "8",
            "--transfer-lifecycle-log-limit",
            "16",
        ])
        .unwrap();
        assert_eq!(parsed.mode, Mode::Stdio);
        assert_eq!(parsed.state_dir, Some(PathBuf::from("state")));
        assert_eq!(parsed.heartbeat_ms, Some(250));
        assert_eq!(parsed.upload_progress_ms, Some(0));
        assert_eq!(parsed.download_progress_ms, Some(1500));
        assert_eq!(parsed.transfer_progress_log_limit, Some(8));
        assert_eq!(parsed.transfer_lifecycle_log_limit, Some(16));

        let help = parse(&["--help"]).unwrap();
        assert_eq!(help.mode, Mode::Help);
    }

    #[test]
    fn rejects_invalid_transfer_flags() {
        assert_eq!(
            parse(&["--stdio", "--transfer-progress-log-limit", "0"]).unwrap_err(),
            "--transfer-progress-log-limit must be greater than zero"
        );
        assert!(
            parse(&["--stdio", "--transfer-progress-log-limit", "-1"])
                .unwrap_err()
                .contains("invalid --transfer-progress-log-limit value")
        );
        assert!(
            parse(&["--stdio", "--transfer-progress-log-limit", "many"])
                .unwrap_err()
                .contains("invalid --transfer-progress-log-limit value")
        );
        assert_eq!(
            parse(&["--stdio", "--transfer-progress-log-limit"]).unwrap_err(),
            "--transfer-progress-log-limit needs a number"
        );
        assert_eq!(
            parse(&["--stdio", "--transfer-lifecycle-log-limit", "0"]).unwrap_err(),
            "--transfer-lifecycle-log-limit must be greater than zero"
        );
        assert!(
            parse(&["--stdio", "--transfer-lifecycle-log-limit", "-1"])
                .unwrap_err()
                .contains("invalid --transfer-lifecycle-log-limit value")
        );
        assert!(
            parse(&["--stdio", "--transfer-lifecycle-log-limit", "many"])
                .unwrap_err()
                .contains("invalid --transfer-lifecycle-log-limit value")
        );
        assert_eq!(
            parse(&["--stdio", "--transfer-lifecycle-log-limit"]).unwrap_err(),
            "--transfer-lifecycle-log-limit needs a number"
        );
        assert!(
            parse(&["--stdio", "--upload-progress-ms", "later"])
                .unwrap_err()
                .contains("invalid --upload-progress-ms value")
        );
        assert_eq!(
            parse(&["--stdio", "--download-progress-ms"]).unwrap_err(),
            "--download-progress-ms needs a number"
        );
        assert!(
            parse(&["--stdio", "--download-progress-ms", "-5"])
                .unwrap_err()
                .contains("invalid --download-progress-ms value")
        );
    }

    #[test]
    fn usage_documents_transfer_flags() {
        assert!(USAGE.contains("--upload-progress-ms"));
        assert!(USAGE.contains("--download-progress-ms"));
        assert!(USAGE.contains("--transfer-progress-log-limit"));
        assert!(USAGE.contains("--transfer-lifecycle-log-limit"));
    }

    #[test]
    fn parses_daemon_and_attach_modes_and_rejects_conflicts() {
        let daemon = parse(&["--daemon", "--state-dir", "s", "--heartbeat-ms", "250"]).unwrap();
        assert_eq!(daemon.mode, Mode::Daemon);
        assert_eq!(daemon.state_dir, Some(PathBuf::from("s")));
        assert_eq!(daemon.heartbeat_ms, Some(250));

        let attach = parse(&["--attach", "--state-dir", "s", "--upload-progress-ms", "0"]).unwrap();
        assert_eq!(attach.mode, Mode::Attach);
        assert_eq!(attach.upload_progress_ms, Some(0));

        assert!(parse(&["--daemon", "--attach"]).is_err());
        assert!(parse(&["--stdio", "--daemon"]).is_err());
        assert!(parse(&["--attach", "--info"]).is_err());
    }

    #[test]
    fn usage_documents_daemon_and_attach() {
        assert!(USAGE.contains("--daemon"));
        assert!(USAGE.contains("--attach"));
    }

    #[test]
    fn build_core_reports_the_resolved_server_home() {
        let args = parse(&["--stdio"]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let layout = StateLayout::new(dir.path());
        let core = build_core(&args, &layout);
        let value = core
            .call(
                cob_server_protocol::METHOD_HOST_INFO,
                &serde_json::json!({}),
            )
            .unwrap();
        let info: cob_server_protocol::HostInfoResult = serde_json::from_value(value).unwrap();
        assert!(!info.home.is_empty());
        assert_eq!(info.home, server_host_home().display().to_string());
    }
}
