//! `cobdeck-server`: remote workspace server for CobDeck.
//!
//! Modes:
//!   --stdio          serve the protocol on stdin/stdout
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

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use cob_server_core::Core;
use cob_server_protocol::{
    ClientMessage, DEFAULT_HEARTBEAT_INTERVAL_MS, ErrorCode, FrameError, ProtocolError,
    ServerMessage, decode, read_frame, write_message,
};
use cobdeck_server::state::{LockError, ServerLock, StateLayout};
use cobdeck_server::{CancelRegistry, Connection, Progress, ServerConfig};

const USAGE: &str = "\
cobdeck-server — remote workspace server for CobDeck

USAGE:
    cobdeck-server --stdio [--state-dir PATH] [--heartbeat-ms N]
                   [--upload-progress-ms N] [--download-progress-ms N]
                   [--transfer-progress-log-limit N]
                   [--transfer-lifecycle-log-limit N]
    cobdeck-server --info
    cobdeck-server --version

OPTIONS:
    --upload-progress-ms N         upload progress throttle in ms (0 = every chunk, default 100)
    --download-progress-ms N       download progress throttle in ms (0 = every chunk, default 100)
    --transfer-progress-log-limit N  retained progress snapshots per workspace log (> 0, default 32)
    --transfer-lifecycle-log-limit N retained lifecycle events per workspace log (> 0, default 64)
";

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Stdio,
    Info,
    Version,
    Help,
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    mode: Mode,
    state_dir: Option<PathBuf>,
    heartbeat_ms: Option<u64>,
    upload_progress_ms: Option<u64>,
    download_progress_ms: Option<u64>,
    transfer_progress_log_limit: Option<usize>,
    transfer_lifecycle_log_limit: Option<usize>,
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
    let mut mode = None;
    let mut state_dir = None;
    let mut heartbeat_ms = None;
    let mut upload_progress_ms = None;
    let mut download_progress_ms = None;
    let mut transfer_progress_log_limit = None;
    let mut transfer_lifecycle_log_limit = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--stdio" => set_mode(&mut mode, Mode::Stdio)?,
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
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Args {
        mode: mode.unwrap_or(Mode::Help),
        state_dir,
        heartbeat_ms,
        upload_progress_ms,
        download_progress_ms,
        transfer_progress_log_limit,
        transfer_lifecycle_log_limit,
    })
}

fn set_mode(slot: &mut Option<Mode>, mode: Mode) -> Result<(), String> {
    if slot.is_some() {
        return Err("choose exactly one of --stdio, --info or --version".to_string());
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
    }
}

enum Input {
    Message(ClientMessage),
    DecodeError(ProtocolError),
    FrameError(FrameError),
    Eof,
    Wake,
}

fn serve_stdio(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let layout = match args.state_dir {
        Some(root) => StateLayout::new(root),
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

    let heartbeat =
        Duration::from_millis(args.heartbeat_ms.unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_MS));
    let mut core = Core::new();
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
    let config = ServerConfig::new().with_heartbeat_interval(heartbeat);
    let mut connection = Connection::with_core(config, Arc::new(core));
    let mut out = io::stdout().lock();

    // Frames and event wake-ups share one bounded channel. Wake-ups are
    // coalesced: if the channel is full the loop already has pending work and
    // will poll events before blocking again.
    let (input_tx, input_rx) = sync_channel::<Input>(16);
    let wake_input = input_tx.clone();
    connection.set_event_wake(move || {
        let _ = wake_input.try_send(Input::Wake);
    });
    // The reader thread decodes frames so a `Cancel` flips its token as soon
    // as the bytes arrive. Everything else is forwarded to the main loop.
    // `files.search`, `files.find`, and read-only Git queries
    // (`git.status`/`diff`/`log`/`show`/`branches`) run on worker threads; the
    // main loop keeps serving other requests and heartbeats, then writes
    // completed responses on its own thread (single writer for stdout).
    //
    // Limits of this transport:
    // - Git queries have no cancellation hook in Core: `Cancel` answers the
    //   client immediately with `cancelled` and drops the late result, but the
    //   worker keeps running until the query finishes. Git writes and other
    //   RPCs still run synchronously on the main loop.
    // - Concurrent pending worker threads are not capped; each request starts
    //   one OS thread that exits once its work finishes or is cancelled.
    let cancel_registry = CancelRegistry::new();
    connection.set_cancel_registry(cancel_registry.clone());
    let reader_registry = cancel_registry;
    let frame_tx: SyncSender<Input> = input_tx;
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = io::BufReader::new(stdin.lock());
        loop {
            match read_frame(&mut reader) {
                Ok(Some(frame)) => match decode::<ClientMessage>(&frame) {
                    Ok(message) => {
                        if let ClientMessage::Cancel { id } = &message {
                            reader_registry.cancel(*id);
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
            Ok(Input::FrameError(error)) => return Err(Box::new(error)),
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
}
