#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod clipboard;
mod find;
mod fonts;
mod markdown;
mod runtime;
mod starship;
mod theme;
mod ui;

use gpui::{AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};

fn init_logging() {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Some(dir) = dirs::data_local_dir() {
        let path = dir.join(cob_brand::SLUG).join(cob_brand::LOG_FILE);
        if std::fs::create_dir_all(path.parent().unwrap_or(&dir)).is_ok() {
            if let Ok(file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                builder.target(env_logger::Target::Pipe(Box::new(file)));
            }
        }
    }
    let _ = builder.try_init();
}

fn main() {
    enable_dpi_awareness();
    init_logging();

    gpui::Application::new().run(|cx| {
        fonts::install(cx);
        let state_path = app::default_state_path();
        let settings =
            cob_config::AppSettings::load_or_default(&cob_config::settings_path(&state_path));
        let width = settings.window_width.unwrap_or(1600.0);
        let height = settings.window_height.unwrap_or(900.0);
        let width = width.clamp(760.0, 1600.0);
        let height = height.clamp(480.0, 900.0);
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(cob_brand::NAME.into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_min_size: Some(size(px(760.0), px(480.0))),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| app::CobDeckApp::new(window, cx)),
        )
        .unwrap_or_else(|error| panic!("failed to open the {} window: {error}", cob_brand::NAME));

        cx.activate(true);
    });
}

#[cfg(windows)]
fn enable_dpi_awareness() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    }

    const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
    unsafe {
        let result = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = result;
    }
}

#[cfg(not(windows))]
fn enable_dpi_awareness() {}
