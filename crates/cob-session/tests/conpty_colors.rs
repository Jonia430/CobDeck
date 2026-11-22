//! Windows console colours: a PowerShell pane must not paint the console's
//! legacy default background.
//!
//! The inbox console host renders the legacy "grey on black" default attribute
//! as an explicit 16-colour VT value, so PowerShell's line editor asks for an
//! ANSI black background on every cell it repaints. In a theme whose ANSI 0
//! differs from the terminal background that paints a visible band over the
//! input line, and PSReadLine only re-sends the shortened line after Backspace,
//! so the band outlives the text. `spawn_local` therefore starts a PowerShell
//! pane with `black_background_is_default` and the cells paint the pane base.
//!
//! The test paints a bright-white-on-black run on a blank row: the foreground
//! differs from the console default, which is what makes the host emit the
//! background explicitly even on hosts that normalise the plain default
//! attribute (microsoft/terminal#6698).
#![cfg(windows)]

use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use cob_session::{SessionConfig, spawn_local};

const CONPTY_VERSION: &str = "1.25.261109001";

/// Copy the vendored ConPTY runtime beside the test executable, exactly as the
/// shipped application has it.
fn stage_vendored_runtime() {
    let exe = std::env::current_exe().expect("test executable path");
    let exe_dir = exe.parent().expect("test executable directory");
    let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/conpty")
        .join(CONPTY_VERSION)
        .join("x64");
    for name in ["conpty.dll", "OpenConsole.exe"] {
        let source = vendor.join(name);
        if !source.is_file() {
            continue;
        }
        let target = exe_dir.join(name);
        if !target.is_file() {
            fs::copy(&source, &target).expect("stage the ConPTY runtime");
        }
    }
}

#[test]
fn a_powershell_pane_does_not_paint_ansi_black_as_a_band() {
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

    let prompt = Instant::now() + Duration::from_secs(30);
    while Instant::now() < prompt {
        if handle
            .frames()
            .peek()
            .is_some_and(|frame| frame.visible_text().contains("PS "))
        {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    // Let PSReadLine finish drawing the prompt before typing over it.
    thread::sleep(Duration::from_millis(400));

    // Row 6 (1-based) is blank: the prompt and the echo both sit on row 1.
    handle.write(
        b"$e=[char]27; Write-Host -NoNewline \"$e[6;1H$e[40;97mZZZZZ$e[0m\"; Start-Sleep -Seconds 15\r",
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut observed = None;
    while Instant::now() < deadline {
        if let Some(frame) = handle.frames().peek() {
            let row: String = (0..5)
                .filter_map(|col| frame.cell(5, col).map(|cell| cell.ch))
                .collect();
            if row == "ZZZZZ" {
                observed = Some(
                    (0..5)
                        .filter_map(|col| frame.cell(5, col).map(|cell| cell.bg_default))
                        .collect::<Vec<bool>>(),
                );
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }

    assert_eq!(
        observed,
        Some(vec![true; 5]),
        "a PowerShell pane painted the console's legacy default background as a band\ntext:\n{}",
        handle
            .frames()
            .peek()
            .map(|frame| frame.visible_text())
            .unwrap_or_default()
    );
}
