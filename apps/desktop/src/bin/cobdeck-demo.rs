//! A tiny scripted agent used to exercise OSC 7501 and waiting/blocked status.
//!
//! It intentionally does not call a model. The desktop app launches it through
//! the same PTY and status pipeline as a real agent.

use std::io::{self, BufRead, Write};
use std::thread;
use std::time::Duration;

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let _ = writeln!(stdout, "\x1b]0;{} Demo\x07", cob_brand::NAME);
    let _ = writeln!(
        stdout,
        "{}: a scripted agent, no model calls.",
        cob_brand::DEMO_AGENT
    );
    let _ = writeln!(stdout, "It exercises OSC 7501 and approval-wait status.");
    let _ = writeln!(stdout);
    state(&mut stdout, "working", "reading the repository");
    thread::sleep(Duration::from_millis(900));
    let _ = writeln!(stdout, "I want to run: cargo test --workspace");
    let _ = writeln!(stdout, "Allow? [y/N]");
    state(&mut stdout, "waiting", "approval: run the test suite");
    let _ = stdout.flush();

    let mut line = String::new();
    if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let approved = line.trim().eq_ignore_ascii_case("y") || line.trim().eq_ignore_ascii_case("yes");
    if approved {
        state(&mut stdout, "working", "running the test suite");
        let _ = writeln!(stdout, "running…");
        thread::sleep(Duration::from_millis(1200));
        let _ = writeln!(stdout, "all tests passed (demo).");
    } else {
        let _ = writeln!(stdout, "cancelled (demo).");
    }
    state(&mut stdout, "idle", "demo finished");
    let _ = writeln!(stdout, "Type /exit to leave the demo, or press Enter.");
    let _ = stdout.flush();
    let mut exit = String::new();
    let _ = stdin.lock().read_line(&mut exit);
}

fn state(stdout: &mut io::Stdout, state: &str, task: &str) {
    let _ = writeln!(
        stdout,
        "\x1b]7501;{{\"state\":\"{state}\",\"task\":\"{task}\"}}\x07"
    );
    let _ = stdout.flush();
}
