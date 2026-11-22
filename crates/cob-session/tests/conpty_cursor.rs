//! Regression guard for the IME anchor on Windows.
//!
//! Agent TUIs (Claude Code, Codex, ...) paint their own caret and keep the
//! real terminal cursor hidden. The IME composition is anchored on the
//! terminal cursor, so the ConPTY host must still report that hidden cursor's
//! position. The inbox host (conhost.exe) drops cursor moves made while the
//! cursor is hidden; the OpenConsole build that CobDeck ships does not. That
//! difference is what used to leave the pinyin at the end of the input box.
//!
//! The test stages the vendored runtime next to the test executable (the
//! directory `portable-pty` searches) and then measures the actor's cursor
//! after a child hides it and moves it somewhere else.
#![cfg(windows)]

use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use cob_session::{SessionConfig, spawn_local};

const CONPTY_VERSION: &str = "1.25.261109001";

/// Copy the vendored ConPTY runtime beside the test executable. `portable-pty`
/// loads `conpty.dll` from there in preference to the inbox host; loading is
/// lazy, so doing this before the first `spawn_local` is enough.
fn stage_vendored_runtime() {
    let exe = std::env::current_exe().expect("test executable path");
    let exe_dir = exe.parent().expect("test executable directory");
    let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/conpty")
        .join(CONPTY_VERSION)
        .join("x64");
    for name in ["conpty.dll", "OpenConsole.exe"] {
        let source = vendor.join(name);
        assert!(
            source.is_file(),
            "vendored ConPTY runtime is missing: {}",
            source.display()
        );
        let target = exe_dir.join(name);
        if !target.is_file() {
            fs::copy(&source, &target)
                .unwrap_or_else(|error| panic!("cannot stage {}: {error}", target.display()));
        }
    }
}

fn wait_for_prompt(handle: &cob_session::SessionHandle, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if handle
            .frames()
            .peek()
            .is_some_and(|frame| frame.visible_text().contains("PS "))
        {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn the_shipped_conpty_forwards_hidden_cursor_moves() {
    stage_vendored_runtime();

    let handle = spawn_local(SessionConfig {
        program: Some("powershell.exe".into()),
        args: vec!["-NoLogo".into(), "-NoProfile".into()],
        cols: 100,
        rows: 30,
        scrollback: 500,
        ..SessionConfig::default()
    })
    .expect("spawn the shell");

    assert!(
        wait_for_prompt(&handle, Duration::from_secs(30)),
        "PowerShell did not reach a prompt"
    );
    // Let PSReadLine finish drawing before typing over it.
    thread::sleep(Duration::from_millis(400));

    // Move the cursor to the fifth row, hide it there, then move it to row 20,
    // column 40 while it stays hidden. The sleep keeps the shell from drawing
    // a fresh prompt over the result.
    handle.write(
        b"$e=[char]27; [console]::out.write(\"$e[2J$e[5;5HX$e[?25l$e[20;40H\"); Start-Sleep -Seconds 10\r",
    );

    // CUP is 1-based; the frame cursor is 0-based.
    let expected = (19u16, 39u16);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut observed = None;
    while Instant::now() < deadline {
        if let Some(frame) = handle.frames().peek() {
            observed = Some((frame.cursor.row, frame.cursor.col));
            if observed == Some(expected) {
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        observed,
        Some(expected),
        "the ConPTY host did not forward a cursor move made while the cursor was hidden; \
         the inbox host does this on purpose and the vendored conpty.dll must not"
    );
}
