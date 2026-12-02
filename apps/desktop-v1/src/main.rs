#![cfg_attr(windows, windows_subsystem = "windows")]

//! CobDeck 1.0, first version.
//!
//! A real local-terminal workspace assembled from gpui-kit components and the
//! existing `cob-*` domain crates. See `apps/desktop-v1/README.md` for the
//! scope and the known gaps.

mod app;
mod editor;
mod palette;
mod prefs;
mod terminal_pane;

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::*;
use gpui_kit::{App, Bounds, WindowBounds, WindowOptions, px, size};

fn main() {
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
