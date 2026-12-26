//! Command line and local control adapter for cobdeck ctl.
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};
use cob_control_protocol::*;
use std::{
    ffi::OsString,
    io::BufReader,
    net::{SocketAddr, TcpStream},
    time::Duration,
};

pub mod dispatch;
#[cfg(test)]
mod tests;

fn opt(name: &'static str) -> Arg {
    Arg::new(name).long(name)
}
fn flag(name: &'static str) -> Arg {
    opt(name).action(ArgAction::SetTrue)
}
fn pane(name: &'static str) -> Command {
    Command::new(name).arg(opt("pane"))
}
fn create(c: Command) -> Command {
    c.args([opt("cwd"), opt("cmd"), opt("title"), flag("no-focus")])
}
fn cli() -> Command {
    Command::new("ctl")
        .bin_name("cobdeck ctl")
        .subcommand_required(true)
        .arg(
            opt("discovery")
                .requires("caller")
                .help("External CLI only: path to control-*.json"),
        )
        .arg(opt("caller").requires("discovery"))
        .subcommands([
            Command::new("whoami"),
            Command::new("list"),
            create(pane("split"))
                .arg(
                    opt("direction")
                        .value_parser(["row", "column"])
                        .default_value("row"),
                )
                .arg(opt("ratio").value_parser(|s: &str| {
                    s.parse::<f32>()
                        .ok()
                        .filter(|v| (0.0..=1.0).contains(v))
                        .ok_or("expected 0..1")
                })),
            create(Command::new("new-tab")),
            pane("rename-pane").arg(opt("title").required(true)),
            Command::new("rename-tab")
                .arg(opt("tab"))
                .arg(opt("title").required(true)),
            pane("send")
                .arg(Arg::new("text").required(true))
                .arg(flag("no-enter")),
            pane("capture"),
            pane("kill"),
            pane("focus"),
            pane("wait")
                .args([
                    flag("agent-idle"),
                    flag("exit"),
                    opt("pattern").value_parser(clap::builder::NonEmptyStringValueParser::new()),
                ])
                .group(
                    ArgGroup::new("condition")
                        .args(["agent-idle", "exit", "pattern"])
                        .required(true),
                )
                .arg(opt("timeout-ms").value_parser(clap::value_parser!(u64))),
        ])
}
fn command(m: &ArgMatches) -> ControlCommand {
    let (name, a) = m.subcommand().unwrap();
    let get = |key: &str| a.get_one::<String>(key).cloned();
    let target = || get("pane");
    use ControlCommand::*;
    match name {
        "whoami" => Whoami,
        "list" => List,
        "split" => Split(SplitParams {
            pane_id: target(),
            direction: if get("direction").as_deref() == Some("column") {
                SplitDirection::Column
            } else {
                SplitDirection::Row
            },
            ratio: a.get_one("ratio").copied(),
            cwd: get("cwd"),
            cmd: get("cmd"),
            title: get("title"),
            no_focus: a.get_flag("no-focus"),
        }),
        "new-tab" => NewTab(NewTabParams {
            cwd: get("cwd"),
            cmd: get("cmd"),
            title: get("title"),
            no_focus: a.get_flag("no-focus"),
        }),
        "rename-pane" => RenamePane(RenamePaneParams {
            pane_id: target(),
            title: get("title").unwrap(),
        }),
        "rename-tab" => RenameTab(RenameTabParams {
            tab_id: get("tab"),
            title: get("title").unwrap(),
        }),
        "send" => Send(SendParams {
            pane_id: target(),
            text: get("text").unwrap(),
            enter: !a.get_flag("no-enter"),
        }),
        "capture" => Capture(CaptureParams { pane_id: target() }),
        "kill" => Kill(KillParams { pane_id: target() }),
        "focus" => Focus(FocusParams { pane_id: target() }),
        "wait" => Wait(WaitParams {
            pane_id: target(),
            timeout_ms: a
                .get_one("timeout-ms")
                .copied()
                .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS),
            condition: if let Some(pattern) = get("pattern") {
                WaitCondition::Pattern { pattern }
            } else if a.get_flag("exit") {
                WaitCondition::Exit
            } else {
                WaitCondition::AgentIdle
            },
        }),
        _ => unreachable!(),
    }
}

type Failure = Box<dyn std::error::Error>;

/// Run a pane command with explicit credentials, without changing process environment.
pub fn run_pane(
    addr: SocketAddr,
    pane: &str,
    token: &str,
    args: impl IntoIterator<Item = OsString>,
) -> Result<Response, Failure> {
    let m = cli().try_get_matches_from(args)?;
    if m.contains_id("discovery") {
        return Err("pane credentials cannot be combined with discovery".into());
    }
    exchange(addr, pane, token, command(&m))
}

fn exchange(
    addr: SocketAddr,
    pane: &str,
    token: &str,
    cmd: ControlCommand,
) -> Result<Response, Failure> {
    if !addr.ip().is_loopback() || token.is_empty() || pane.is_empty() {
        return Err("invalid local control credentials".into());
    }
    let extra = match &cmd {
        ControlCommand::Wait(w) => w.timeout_ms,
        _ => 0,
    };
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(Some(Duration::from_millis(extra.saturating_add(5000))))?;
    let request = Envelope::Request(Request::new(1, cmd));
    write_line(
        &mut stream,
        &serde_json::json!({"caller":pane,"token":token,"request":request}),
    )?;
    let mut input = BufReader::new(stream);
    loop {
        match read_message::<_, Envelope>(&mut input)? {
            Some(Envelope::Event(_)) => continue,
            Some(Envelope::Response(r)) if r.id == 1 && (r.is_ok() || r.is_err()) => return Ok(r),
            _ => return Err("invalid or missing control response".into()),
        }
    }
}

pub fn run(args: impl Iterator<Item = OsString>) -> i32 {
    let m = match cli().try_get_matches_from(args) {
        Ok(m) => m,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    let result = (|| -> Result<Response, Failure> {
        let var = |key: &str| std::env::var(key);
        if let Some(file) = m.get_one::<String>("discovery") {
            if [
                "COBDECK_CONTROL_ENDPOINT",
                "COBDECK_PANE_ID",
                "COBDECK_CONTROL_TOKEN",
            ]
            .iter()
            .any(|k| std::env::var_os(k).is_some())
            {
                return Err("pane credentials cannot be combined with discovery".into());
            }
            let data: serde_json::Value = serde_json::from_slice(&std::fs::read(file)?)?;
            if data["version"] != PROTOCOL_VERSION {
                return Err("unsupported discovery version".into());
            }
            return exchange(
                data["endpoint"]
                    .as_str()
                    .ok_or("missing endpoint")?
                    .parse()?,
                m.get_one::<String>("caller").unwrap(),
                data["admin_token"].as_str().ok_or("missing admin token")?,
                command(&m),
            );
        }
        exchange(
            var("COBDECK_CONTROL_ENDPOINT")?.parse()?,
            &var("COBDECK_PANE_ID")?,
            &var("COBDECK_CONTROL_TOKEN")?,
            command(&m),
        )
    })();
    match result {
        Ok(r) => {
            let code = i32::from(r.is_err());
            println!("{}", serde_json::to_string(&Envelope::Response(r)).unwrap());
            code
        }
        Err(e) => {
            eprintln!("cobdeck ctl: {e}");
            1
        }
    }
}
