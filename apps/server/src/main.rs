//! `cobdeck-server`: remote workspace server for CobDeck.
//!
//! Modes:
//!   --stdio          serve the protocol on stdin/stdout
//!   --info           print a one-line JSON description and exit
//!   --version        print the version and exit
//!   --state-dir DIR  override the state root (default `~/.cobdeck`)
//!   --heartbeat-ms N override the heartbeat interval (default 15000)

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use cob_server_protocol::{
    ClientMessage, DEFAULT_HEARTBEAT_INTERVAL_MS, ErrorCode, FrameError, ProtocolError,
    ServerMessage, decode, read_frame, write_message,
};
use cobdeck_server::state::{LockError, ServerLock, StateLayout};
use cobdeck_server::{Connection, Progress, ServerConfig};

const USAGE: &str = "\
cobdeck-server — remote workspace server for CobDeck

USAGE:
    cobdeck-server --stdio [--state-dir PATH] [--heartbeat-ms N]
    cobdeck-server --info
    cobdeck-server --version
";

enum Mode {
    Stdio,
    Info,
    Version,
    Help,
}

struct Args {
    mode: Mode,
    state_dir: Option<PathBuf>,
    heartbeat_ms: Option<u64>,
}

fn parse_args() -> Result<Args, String> {
    let mut mode = None;
    let mut state_dir = None;
    let mut heartbeat_ms = None;
    let mut iter = std::env::args().skip(1);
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
                let value = iter
                    .next()
                    .ok_or_else(|| "--heartbeat-ms needs a number".to_string())?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --heartbeat-ms value: {value}"))?;
                if parsed == 0 {
                    return Err("--heartbeat-ms must be greater than zero".to_string());
                }
                heartbeat_ms = Some(parsed);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Args {
        mode: mode.unwrap_or(Mode::Help),
        state_dir,
        heartbeat_ms,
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
    Frame(Result<Option<Vec<u8>>, FrameError>),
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
    let mut connection = Connection::new(ServerConfig::new().with_heartbeat_interval(heartbeat));
    let mut out = io::stdout().lock();

    // Frames and event wake-ups share one bounded channel. Wake-ups are
    // coalesced: if the channel is full the loop already has pending work and
    // will poll events before blocking again.
    let (input_tx, input_rx) = sync_channel::<Input>(16);
    let wake_input = input_tx.clone();
    connection.set_event_wake(move || {
        let _ = wake_input.try_send(Input::Wake);
    });
    let frame_tx: SyncSender<Input> = input_tx;
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = io::BufReader::new(stdin.lock());
        loop {
            let item = read_frame(&mut reader);
            let finished = !matches!(item, Ok(Some(_)));
            if frame_tx.send(Input::Frame(item)).is_err() || finished {
                break;
            }
        }
    });

    loop {
        let wait = connection.next_tick_in(Instant::now());
        match input_rx.recv_timeout(wait) {
            Ok(Input::Frame(Ok(Some(frame)))) => {
                let message = match decode::<ClientMessage>(&frame) {
                    Ok(message) => message,
                    Err(error) => {
                        write_message(&mut out, &ServerMessage::Error { error })?;
                        continue;
                    }
                };
                if connection.on_message(message, &mut out)? == Progress::Close {
                    break;
                }
                if connection.poll_events(&mut out)? == Progress::Close {
                    break;
                }
            }
            Ok(Input::Frame(Ok(None))) => break,
            Ok(Input::Frame(Err(FrameError::TooLarge { limit }))) => {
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
            Ok(Input::Frame(Err(error))) => return Err(Box::new(error)),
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
