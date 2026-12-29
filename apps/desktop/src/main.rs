#![cfg_attr(windows, windows_subsystem = "windows")]

//! CobDeck 1.0, first version.
//!
//! A real terminal workspace assembled from gpui-kit components and the
//! existing `cob-*` domain crates. See `apps/desktop/README.md` for the
//! scope and the known gaps.

mod app;
mod backend;
mod chat_pane;
mod command_history;
mod quick_commands;
mod connections;
mod control;
mod diff_pane;
mod editor;
mod editor_model;
mod file_ops;
mod fonts;
mod frame_budget;
mod i18n;
mod image_cache;
mod image_viewer;
mod last_session;
mod layout_store;
mod legacy_migration;
mod local_server;
mod markdown;
mod palette;
mod pane_dock;
mod platform;
mod prefs;
mod remote;
mod remote_server;
mod runtime;
mod search_model;
#[allow(dead_code)]
mod server_backend;
mod server_events;
#[allow(dead_code)]
mod server_git;
mod server_session;
mod terminal_pane;
mod terminal_title_buttons;
mod theme;
mod tool_panel;
mod ui;
mod updates;
mod window_close;

use std::io::Write;

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::*;
use gpui_kit::{App, Bounds, WindowBounds, WindowOptions, px, size};

/// A panic on GPUI's executor is non-unwinding and aborts the process, so
/// stderr is gone for a `windows_subsystem = "windows"` build. Record the
/// message and backtrace in the state directory before the abort.
fn install_panic_hook() {
    let path = prefs::ensure_state_dir().join("panic.log");
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write as _;
        let message = format!("{info}");
        let backtrace = std::backtrace::Backtrace::force_capture();
        eprintln!("{message}\n{backtrace}");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let timestamp = cob_brand::time::beijing_log_timestamp(std::time::SystemTime::now());
            let _ = writeln!(
                file,
                "=== panic at {timestamp} ===\n{message}\n{backtrace}\n"
            );
        }
    }));
}

/// Logs go to the application state directory.
fn init_logging() {
    let path = prefs::ensure_state_dir().join(cob_brand::LOG_FILE);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok();
    let mut builder = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,gpui_windows=warn"),
    );
    builder.format(|buf, record| {
        writeln!(
            buf,
            "[{} {:<5} {}] {}",
            cob_brand::time::beijing_log_timestamp(std::time::SystemTime::now()),
            record.level(),
            record.target(),
            record.args(),
        )
    });
    if let Some(file) = file {
        builder.target(env_logger::Target::Pipe(
            Box::new(file) as Box<dyn Write + Send>
        ));
    }
    let _ = builder.try_init();
}

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("ctl")) {
        // The Windows GUI subsystem has no console when launched interactively.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
        std::process::exit(cob_control_cli::run(std::env::args_os().skip(1)));
    }
    install_panic_hook();
    init_logging();
    let state_dir = prefs::ensure_state_dir();
    if legacy_migration::legacy_state_present(&state_dir) {
        match legacy_migration::migrate_if_needed(&state_dir) {
            Ok(report) => log::info!(
                "0.1 compatibility: imported {} workspace file(s), {} layout file(s) across {} scope(s)",
                report.workspaces,
                report.layouts,
                report.scopes
            ),
            Err(error) => log::warn!("0.1 compatibility: {error}"),
        }
    }
    image_cache::prune(&image_cache::dir(), image_cache::MAX_AGE);
    gpui_kit::application()
        // The desktop shell has no tray or background-session mode. Once its
        // last window is gone, the process must not keep Codex/PTY trees alive.
        .with_quit_mode(gpui_kit::QuitMode::LastWindowClosed)
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx: &mut App| {
            fonts::install(cx);
            gpui_kit::init(cx);
            editor::register_extra_grammars();
            prefs::install(cx);
            control::install(cx);
            app::bind_keys(cx);

            // The window opens where the last run left it: the 0.x shell keeps
            // a saved size, and a 1.0 window that always starts at the default
            // makes every split far narrower than the one the user works in.
            let display = Bounds::maximized(None, cx);
            let prefs = cx.global::<prefs::Prefs>().clone();
            let (width, height) = prefs::initial_window_size(
                &prefs,
                f32::from(display.size.width),
                f32::from(display.size.height),
            );
            let bounds =
                WindowBounds::Windowed(Bounds::centered(None, size(px(width), px(height)), cx));
            // Reopen the previous mode. A remote session first shows a loading
            // window, reconnects with the saved credentials, then replaces
            // itself with the remote window; a failed restore falls back to
            // the local window with the SSH form prefilled.
            let last_session = last_session::load(&prefs::last_session_path());
            // A remote window whose last host was closed removes itself; the
            // process must exit when no window is left.
            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    window_min_size: Some(size(
                        px(prefs::MIN_WINDOW_SIZE.0),
                        px(prefs::MIN_WINDOW_SIZE.1),
                    )),
                    ..TitleBar::window_options()
                },
                cx,
                move |window, cx| {
                    // The custom title bar draws its own caption, but the OS
                    // window still needs a title for Task Manager, Alt+Tab and
                    // the taskbar hover card.
                    window.set_window_title(cob_brand::NAME);
                    cx.new(|cx| match &last_session {
                        Some(last_session::LastSession::Remote {
                            user,
                            host,
                            port,
                            hosts,
                        }) => app::DeckApp::new_restoring_remote(
                            window,
                            cx,
                            user.clone(),
                            host.clone(),
                            *port,
                            hosts.clone(),
                        ),
                        _ => app::DeckApp::new(window, cx),
                    })
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
