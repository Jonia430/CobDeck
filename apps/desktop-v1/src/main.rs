#![cfg_attr(windows, windows_subsystem = "windows")]

//! CobDeck 1.0, first version.
//!
//! A real local-terminal workspace assembled from gpui-kit components and the
//! existing `cob-*` domain crates. See `apps/desktop-v1/README.md` for the
//! scope and the known gaps.

mod app;
mod backend;
mod diff_pane;
mod editor;
mod editor_model;
mod file_ops;
mod layout_store;
mod markdown;
mod palette;
mod pane_frame;
mod prefs;
mod remote;
mod runtime;
mod search_model;
mod terminal_pane;
mod tool_panel;
mod ui;

use std::io::Write;

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::*;
use gpui_kit::{App, Bounds, WindowBounds, WindowOptions, px, size};

/// Logs go to the 1.0 state directory, never the 0.x installation's log.
fn init_logging() {
    let path = prefs::ensure_state_dir().join(format!("{}-v1.log", cob_brand::SLUG));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok();
    let mut builder = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,gpui_windows=warn"),
    );
    if let Some(file) = file {
        builder.target(env_logger::Target::Pipe(
            Box::new(file) as Box<dyn Write + Send>
        ));
    }
    let _ = builder.try_init();
}

fn main() {
    init_logging();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            prefs::install(cx);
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
                |window, cx| cx.new(|cx| app::DeckApp::new(window, cx)),
            )
            .expect("failed to open the CobDeck 1.0 window");
            cx.activate(true);
        });
}
