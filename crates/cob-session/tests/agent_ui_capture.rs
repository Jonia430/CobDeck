//! Opt-in capture harness for a real agent TUI (S1 verification).
//!
//! Spawns the user's shell in a PTY, starts `claude` the way a user would, and
//! records the visible screen plus the actor's own agent verdict at each
//! scenario. Screens are written to `target/agent-ui/<stamp>/` so a rule that
//! misfires can be fixed against real evidence and frozen as a synthetic
//! `cob-agent::detect` test.
//!
//! It is ignored and additionally requires `COBDECK_AGENT_UI_CAPTURE=1`, so a
//! normal `cargo test --workspace` never launches an agent:
//!
//! ```text
//! COBDECK_AGENT_UI_CAPTURE=1 cargo test -p cob-session --test agent_ui_capture
//!     -- --ignored --nocapture
//! ```
//!
//! `COBDECK_AGENT_UI_SCENARIO` narrows the run to one scenario (`idle`,
//! `cursor`, `working`, `permission`, `ask`, `ask-multi`, `transcript`, `btw`,
//! `narrow`, `exit`).
//! `COBDECK_AGENT_UI_ARGS` overrides the CLI arguments passed to `claude`
//! (default: `--permission-mode manual` plus a session settings file that asks
//! for Bash/Write/Edit approval, so approvals are actually shown).
#![cfg(windows)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cob_agent::{Screen, detect};
use cob_session::{SessionConfig, SessionHandle, spawn_local};
use cob_term_core::Frame;

const ENABLE_ENV: &str = "COBDECK_AGENT_UI_CAPTURE";
const SCENARIO_ENV: &str = "COBDECK_AGENT_UI_SCENARIO";
const ARGS_ENV: &str = "COBDECK_AGENT_UI_ARGS";

struct Capture {
    handle: SessionHandle,
    dir: PathBuf,
    saved: usize,
    /// Status transitions seen since the last save, as `status/reason/rule`.
    observed: Vec<String>,
    last_state: String,
}

impl Capture {
    fn new(dir: PathBuf) -> Self {
        // A scratch workspace keeps the capture (and any file the agent tries
        // to write) inside the build directory. `COBDECK_AGENT_UI_CWD` points
        // the shell at a trusted workspace instead, which is required for
        // settings that are gated on workspace trust (statusLine, hooks).
        let cwd = std::env::var("COBDECK_AGENT_UI_CWD")
            .map(PathBuf::from)
            .unwrap_or_else(|_| dir.clone());
        let handle = spawn_local(SessionConfig {
            program: Some("powershell.exe".into()),
            args: vec!["-NoLogo".into(), "-NoProfile".into()],
            cwd: Some(cwd),
            cols: 100,
            rows: 32,
            scrollback: 4_000,
            ..SessionConfig::default()
        })
        .expect("spawn the shell");
        Self {
            handle,
            dir,
            saved: 0,
            observed: Vec::new(),
            last_state: String::new(),
        }
    }

    fn frame(&self) -> Option<Arc<Frame>> {
        self.handle.frames().peek()
    }

    fn text(&self) -> String {
        self.frame()
            .map(|frame| frame.visible_text())
            .unwrap_or_default()
    }

    fn title(&self) -> String {
        self.handle.meta().title.clone().unwrap_or_default()
    }

    fn state(&self) -> String {
        let meta = self.handle.meta();
        format!(
            "{:?}/{:?}/{:?}",
            meta.status, meta.diagnostics.reason, meta.diagnostics.screen_rule
        )
    }

    /// Poll the actor's verdict while output streams and keep transitions.
    fn note_states(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            let state = self.state();
            if state != self.last_state {
                self.last_state = state.clone();
                self.observed.push(state);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn save(&mut self, label: &str) -> String {
        self.note_states(Duration::from_millis(0));
        let text = self.text();
        let title = self.title();
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        let screen = Screen {
            title: title.clone(),
            lines,
        };
        let detection = detect("claude", &screen);
        let meta = self.handle.meta();
        let mut report = String::new();
        report.push_str(&format!("label: {label}\n"));
        report.push_str(&format!("title: {title:?}\n"));
        // The cursor is what the IME anchors on. Agent TUIs hide the real
        // cursor and draw their own caret, so this row/column shows whether
        // the ConPTY host forwarded the hidden position (OpenConsole does,
        // the inbox host does not).
        match self.frame() {
            Some(frame) => report.push_str(&format!(
                "cursor: row={} col={} visible={} display_offset={}\n",
                frame.cursor.row, frame.cursor.col, frame.cursor.visible, frame.display_offset,
            )),
            None => report.push_str("cursor: none\n"),
        }
        report.push_str(&format!(
            "agent: {:?} source: {:?} status: {:?} reason: {:?} finished_unread: {}\n",
            meta.agent.as_ref().map(|agent| agent.id.as_str()),
            meta.agent_source,
            meta.status,
            meta.diagnostics.reason,
            meta.finished_unread,
        ));
        report.push_str(&format!(
            "diagnostics: has_manifest={} rule={:?} visible_idle={} visible_blocker={} visible_working={}\n",
            meta.diagnostics.has_manifest,
            meta.diagnostics.screen_rule,
            meta.diagnostics.visible_idle,
            meta.diagnostics.visible_blocker,
            meta.diagnostics.visible_working,
        ));
        match &detection {
            Some(detection) => report.push_str(&format!(
                "pure detect: {:?} rule={} idle={} blocker={} working={}\n",
                detection.state,
                detection.rule,
                detection.visible_idle,
                detection.visible_blocker,
                detection.visible_working,
            )),
            None => report.push_str("pure detect: none\n"),
        }
        report.push_str(&format!(
            "observed states: {}\n",
            self.observed.join(" -> ")
        ));
        report.push_str("--- screen ---\n");
        report.push_str(&text);
        report.push('\n');

        self.saved += 1;
        let path = self.dir.join(format!("{:02}-{label}.txt", self.saved));
        fs::write(&path, report).expect("write capture");
        println!("captured {label} -> {}", path.display());
        self.observed.clear();
        text
    }

    fn wait_for(&self, needle: &str, timeout: Duration) -> bool {
        self.wait_for_any(&[needle], timeout)
    }

    fn wait_for_any(&self, needles: &[&str], timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let text = self.text();
            if needles.iter().any(|needle| text.contains(needle)) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Wait until the visible screen is stable for `stable` and then save it.
    fn settle_and_save(&mut self, label: &str, stable: Duration, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        let mut previous = String::new();
        let mut since = Instant::now();
        while Instant::now() < deadline {
            let current = self.text();
            if current == previous {
                if since.elapsed() >= stable {
                    break;
                }
            } else {
                previous = current;
                since = Instant::now();
            }
            thread::sleep(Duration::from_millis(50));
        }
        self.save(label)
    }

    fn type_text(&self, text: &str) {
        self.handle.write(text.as_bytes());
        thread::sleep(Duration::from_millis(120));
    }

    fn type_line(&self, text: &str) {
        self.type_text(text);
        // Claude Code brackets a fast paste and needs a moment before Enter is
        // treated as submit instead of part of the paste.
        thread::sleep(Duration::from_millis(500));
        self.handle.write(b"\r");
    }
}

fn artifact_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0);
    let dir = std::env::current_dir()
        .expect("cwd")
        .join("target")
        .join("agent-ui")
        .join(stamp.to_string());
    fs::create_dir_all(&dir).expect("create artifact dir");
    dir
}

/// A session-scoped settings file that forces approval prompts. The user's own
/// settings may allow Bash/Write outright, which would hide the UI under test.
///
/// `COBDECK_AGENT_UI_STATUSLINE=1` adds a repeating command status line, which
/// rewrites the bottom row after the input caret. That is the state in which
/// the IME anchor regression shows up: the inbox ConPTY host drops cursor
/// moves made while the cursor is hidden, so the frame cursor ends up on the
/// status line instead of the input caret.
fn approval_settings(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("settings.json");
    let statusline = if std::env::var("COBDECK_AGENT_UI_STATUSLINE").as_deref() == Ok("1") {
        r#","statusLine":{"type":"command","command":"cmd /c echo DeepSeek-frame-status"}"#
    } else {
        ""
    };
    fs::write(
        &path,
        format!(
            r#"{{"permissions":{{"ask":["Bash","Write","Edit"],"defaultMode":"manual"}}{statusline}}}"#
        ),
    )
    .expect("write settings");
    path
}

#[test]
#[ignore = "launches a real agent TUI; requires COBDECK_AGENT_UI_CAPTURE=1"]
fn capture_claude_code_ui() {
    if std::env::var(ENABLE_ENV).as_deref() != Ok("1") {
        eprintln!("{ENABLE_ENV} is not 1; skipping the agent UI capture");
        return;
    }
    let scenario = std::env::var(SCENARIO_ENV).unwrap_or_else(|_| "all".to_string());
    let dir = artifact_dir();
    let settings = approval_settings(&dir);
    let args = std::env::var(ARGS_ENV).unwrap_or_else(|_| {
        format!(
            "--permission-mode manual --settings \"{}\"",
            settings.display()
        )
    });
    println!("capture directory: {}", dir.display());
    println!("claude arguments: {args}");
    let mut capture = Capture::new(dir);

    if !capture.wait_for("PS ", Duration::from_secs(20)) {
        panic!("PowerShell did not start:\n{}", capture.text());
    }

    // Drop the nesting markers this harness inherits from the Claude Code
    // session that runs it; otherwise the child shows "Transcript saving is
    // off" and starts in a different permission mode.
    capture.type_text(
        "Remove-Item Env:CLAUDECODE, Env:CLAUDE_CODE_CHILD_SESSION -ErrorAction SilentlyContinue;",
    );
    capture.type_line(&format!("claude {args}"));

    let started = capture.wait_for_any(
        &["Quick safety check", "Claude Code", "❯"],
        Duration::from_secs(60),
    );
    if !started {
        capture.save("startup-timeout");
        panic!("Claude Code did not reach a prompt:\n{}", capture.text());
    }
    if capture.text().contains("Quick safety check") {
        capture.save("workspace-trust");
        // The default selection is "No, exit"; move to "Yes, I trust this
        // folder" and confirm. The dialog ignores keys until it has finished
        // drawing, so give it a moment and verify the selection moved.
        thread::sleep(Duration::from_millis(1500));
        capture.handle.write(b"\x1b[B");
        thread::sleep(Duration::from_millis(500));
        capture.save("workspace-trust-selected");
        capture.handle.write(b"\r");
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && !capture.text().contains("? for shortcuts") {
            thread::sleep(Duration::from_millis(100));
        }
    }
    capture.note_states(Duration::from_secs(1));
    capture.settle_and_save(
        "startup",
        Duration::from_millis(800),
        Duration::from_secs(30),
    );

    if scenario == "all" || scenario == "idle" {
        capture.settle_and_save("idle", Duration::from_millis(800), Duration::from_secs(10));
    }

    // The IME composition anchors on the actor's cursor. Agent TUIs hide the
    // real cursor and draw their own caret, so type + Backspace is the moment
    // the ConPTY host must still forward the hidden position.
    if scenario == "all" || scenario == "cursor" {
        // CobDeck reports pane focus as a DECSET 1004 focus event. An agent
        // that re-renders on focus must not leave the real cursor parked at
        // the end of its frame, or the IME anchor drifts there.
        capture.handle.write(b"\x1b[I");
        thread::sleep(Duration::from_millis(400));
        capture.settle_and_save(
            "focus-in",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
        // Shift+Tab rewrites the footer (permission mode). The frame then
        // ends its writes away from the input caret; only a ConPTY host that
        // forwards the hidden cursor keeps the IME anchored at the caret.
        capture.handle.write(b"\x1b[Z");
        thread::sleep(Duration::from_millis(400));
        capture.settle_and_save(
            "footer-change",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
        // A finished turn keeps the transcript above the input box and makes
        // the footer change twice ("esc to interrupt" on and off); that is the
        // state the live repro was captured in.
        capture.type_line("Reply with exactly OK.");
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && capture.text().contains("esc to interrupt") {
            thread::sleep(Duration::from_millis(150));
        }
        thread::sleep(Duration::from_millis(1200));
        capture.settle_and_save(
            "after-turn",
            Duration::from_millis(800),
            Duration::from_secs(10),
        );
        capture.type_text("abc");
        thread::sleep(Duration::from_millis(400));
        capture.settle_and_save("typed", Duration::from_millis(500), Duration::from_secs(5));
        capture.handle.write(b"\x7f");
        thread::sleep(Duration::from_millis(300));
        capture.settle_and_save(
            "after-backspace",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
        for _ in 0..4 {
            capture.handle.write(b"\x7f");
            thread::sleep(Duration::from_millis(120));
        }
        capture.settle_and_save(
            "cleared",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
        // A slash menu rewrites rows above the input while the caret stays
        // put; a ConPTY host that drops the hidden cursor leaves the anchor
        // at whatever was written last.
        capture.type_text("/");
        thread::sleep(Duration::from_millis(600));
        capture.settle_and_save(
            "slash-menu",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
        capture.handle.write(b"\x1b");
        thread::sleep(Duration::from_millis(600));
        capture.settle_and_save(
            "slash-closed",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
    }

    if scenario == "all" || scenario == "working" {
        capture.type_line("Count slowly from 1 to 200, one number per line, then say DONE.");
        let seen = capture.wait_for_any(
            &["esc to interrupt", "· Processing"],
            Duration::from_secs(30),
        );
        // Save immediately: a fast turn can finish before the state poll.
        capture.save(if seen { "working" } else { "working-timeout" });
        capture.note_states(Duration::from_secs(2));
        // Let the turn finish so the following scenarios start from idle.
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline && capture.text().contains("esc to interrupt") {
            thread::sleep(Duration::from_millis(200));
        }
        if capture.text().contains("esc to interrupt") {
            capture.handle.write(b"\x03"); // stop a turn that is still streaming
            thread::sleep(Duration::from_secs(2));
        }
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save(
            "working-done",
            Duration::from_millis(800),
            Duration::from_secs(10),
        );
    }

    if scenario == "all" || scenario == "permission" {
        capture.type_line(
            "Use the Write tool to create a file named cobdeck-approval-test.txt containing hello.",
        );
        let seen = capture.wait_for_any(
            &[
                "Do you want to create",
                "Do you want to proceed?",
                "Do you want to make this edit",
                "create file",
            ],
            Duration::from_secs(60),
        );
        capture.note_states(Duration::from_secs(1));
        capture.save(if seen {
            "permission"
        } else {
            "permission-timeout"
        });
        if seen {
            // Esc cancels the tool request; the turn ends without running it.
            capture.handle.write(b"\x1b");
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline && capture.text().contains("Do you want to") {
                thread::sleep(Duration::from_millis(100));
            }
            capture.note_states(Duration::from_secs(1));
            capture.settle_and_save(
                "permission-dismissed",
                Duration::from_millis(800),
                Duration::from_secs(10),
            );
        }
    }

    if scenario == "ask" || scenario == "ask-multi" || scenario == "all" {
        let prompt = if scenario == "ask-multi" {
            "Use the AskUserQuestion tool to ask me which fruits I like. Header: Fruits. Options: Apple, Banana. Make it multi select. Do not answer it yourself."
        } else {
            "Use the AskUserQuestion tool to ask me which fruit I prefer. Header: Fruit. Options: Apple, Banana. Make it single select. Do not answer it yourself."
        };
        capture.type_line(prompt);
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut seen = false;
        while Instant::now() < deadline {
            let lower = capture.text().to_lowercase();
            if lower.contains("esc to cancel")
                || lower.contains("enter to select")
                || lower.contains("enter to confirm")
                || lower.contains("enter to submit")
            {
                seen = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let label = if scenario == "ask-multi" {
            "ask-multi"
        } else {
            "ask"
        };
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save(
            if seen { label } else { "ask-timeout" },
            Duration::from_millis(600),
            Duration::from_secs(5),
        );
        if seen && scenario != "ask-multi" {
            // Move to the built-in "Type something else" row and open its
            // free-text editor.
            capture.handle.write(b"\x1b[B");
            thread::sleep(Duration::from_millis(200));
            capture.handle.write(b"\x1b[B");
            thread::sleep(Duration::from_millis(200));
            capture.handle.write(b"\r");
            thread::sleep(Duration::from_secs(1));
            capture.note_states(Duration::from_secs(1));
            capture.settle_and_save(
                "ask-other",
                Duration::from_millis(600),
                Duration::from_secs(5),
            );
            capture.type_text("Cherry");
            thread::sleep(Duration::from_millis(400));
            capture.settle_and_save(
                "ask-other-typed",
                Duration::from_millis(500),
                Duration::from_secs(5),
            );
        }
        if seen {
            for _ in 0..2 {
                capture.handle.write(b"\x1b");
                thread::sleep(Duration::from_millis(500));
            }
            capture.note_states(Duration::from_secs(1));
            capture.settle_and_save(
                "ask-dismissed",
                Duration::from_millis(800),
                Duration::from_secs(10),
            );
        }
    }

    if scenario == "all" || scenario == "transcript" {
        capture.type_line("Reply with exactly OK.");
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && capture.text().contains("esc to interrupt") {
            thread::sleep(Duration::from_millis(100));
        }
        thread::sleep(Duration::from_secs(1));
        capture.handle.write(b"\x0f"); // Ctrl+O
        let seen = capture.wait_for("detailed transcript", Duration::from_secs(5));
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save(
            "transcript",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
        if !seen {
            eprintln!("transcript viewer did not appear");
        }
        capture.handle.write(b"\x0f"); // Ctrl+O toggles back
        thread::sleep(Duration::from_secs(1));
    }

    if scenario == "all" || scenario == "btw" {
        capture.type_line("/btw count slowly from 1 to 30, one number per line");
        let opened = capture.wait_for("to close", Duration::from_secs(10));
        capture.note_states(Duration::from_secs(1));
        capture.save("btw-streaming");
        // Wait for the overlay answer to finish, then capture the settled UI.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && capture.text().contains("esc to interrupt") {
            thread::sleep(Duration::from_millis(200));
        }
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save(
            "btw-settled",
            Duration::from_millis(800),
            Duration::from_secs(10),
        );
        if !opened {
            eprintln!("/btw overlay did not appear");
        }
        capture.handle.write(b"\x1b"); // close the overlay, keep the session
        thread::sleep(Duration::from_millis(800));
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save(
            "btw-closed",
            Duration::from_millis(500),
            Duration::from_secs(5),
        );
    }

    if scenario == "all" || scenario == "narrow" {
        capture.handle.resize(40, 32);
        thread::sleep(Duration::from_secs(2));
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save(
            "narrow",
            Duration::from_millis(800),
            Duration::from_secs(10),
        );
        capture.handle.resize(100, 32);
        thread::sleep(Duration::from_secs(1));
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save(
            "wide-again",
            Duration::from_millis(800),
            Duration::from_secs(10),
        );
    }

    if scenario == "all" || scenario == "exit" {
        let before = capture.state();
        capture.type_text("/exit");
        // The slash-command menu accepts text and then one Enter executes the
        // highlighted item; retry because the first Enter can be swallowed
        // while the menu is still opening.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if capture.handle.meta().agent.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(800));
            capture.handle.write(b"\r");
        }
        capture.note_states(Duration::from_secs(1));
        capture.settle_and_save("exit", Duration::from_millis(500), Duration::from_secs(5));
        let meta = capture.handle.meta();
        println!(
            "before exit: {before}; after exit: agent={:?} status={:?} title={:?}",
            meta.agent.as_ref().map(|agent| agent.id.as_str()),
            meta.status,
            capture.title()
        );
        assert!(
            meta.agent.is_none(),
            "the agent badge was not cleared after /exit"
        );
    }
}
