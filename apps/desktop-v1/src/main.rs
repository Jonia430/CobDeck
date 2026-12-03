#![cfg_attr(windows, windows_subsystem = "windows")]

//! CobDeck 1.0, first version.
//!
//! A real local-terminal workspace assembled from gpui-kit components and the
//! existing `cob-*` domain crates. See `apps/desktop-v1/README.md` for the
//! scope and the known gaps.

mod app;
mod diff_pane;
mod editor;
mod editor_model;
mod layout_store;
mod markdown;
mod palette;
mod pane_frame;
mod prefs;
mod terminal_pane;
mod tool_panel;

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

            let bounds =
                WindowBounds::Windowed(Bounds::centered(None, size(px(1440.0), px(900.0)), cx));
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    window_min_size: Some(size(px(980.0), px(620.0))),
                    ..TitleBar::window_options()
                },
                cx,
                |window, cx| cx.new(|cx| app::DeckApp::new(window, cx)),
            )
            .expect("failed to open the CobDeck 1.0 window");
            cx.activate(true);
        });
}
