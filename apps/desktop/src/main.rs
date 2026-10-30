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

const DEFAULT_WINDOW_WIDTH: f32 = 1600.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 900.0;
const MIN_WINDOW_WIDTH: f32 = 760.0;
const MIN_WINDOW_HEIGHT: f32 = 480.0;
/// Keep the window clear of the taskbar and the screen edges. Both are
/// logical pixels, so the margin scales with the display.
const WINDOW_MARGIN_WIDTH: f32 = 48.0;
const WINDOW_MARGIN_HEIGHT: f32 = 96.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct InitialWindowSize {
    width: f32,
    height: f32,
    min_width: f32,
    min_height: f32,
}

/// Fit the restored (or default) window into the current display. A size saved
/// on a 4K desktop can be larger than the logical screen of a high-DPI 1080p
/// laptop, so the old fixed clamp is not enough: it also has to respect the
/// display the window is opening on.
fn initial_window_size(
    saved_width: f32,
    saved_height: f32,
    display_width: f32,
    display_height: f32,
) -> InitialWindowSize {
    let max_width = (display_width - WINDOW_MARGIN_WIDTH).max(1.0);
    let max_height = (display_height - WINDOW_MARGIN_HEIGHT).max(1.0);
    let min_width = MIN_WINDOW_WIDTH.min(max_width);
    let min_height = MIN_WINDOW_HEIGHT.min(max_height);

    InitialWindowSize {
        width: saved_width.clamp(min_width, max_width),
        height: saved_height.clamp(min_height, max_height),
        min_width,
        min_height,
    }
}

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
        let width = settings.window_width.unwrap_or(DEFAULT_WINDOW_WIDTH);
        let height = settings.window_height.unwrap_or(DEFAULT_WINDOW_HEIGHT);
        let display = Bounds::maximized(None, cx);
        let fitted = initial_window_size(
            width,
            height,
            f32::from(display.size.width),
            f32::from(display.size.height),
        );
        let bounds = Bounds::centered(None, size(px(fitted.width), px(fitted.height)), cx);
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
                window_min_size: Some(size(px(fitted.min_width), px(fitted.min_height))),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_window_fits_1080p_at_125_percent_scaling() {
        // 1920x1080 at 125% exposes 1536x864 logical pixels; the old fixed
        // 1600x900 window was wider than the screen.
        let fitted =
            initial_window_size(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT, 1536.0, 864.0);
        assert!(fitted.width <= 1536.0);
        assert!(fitted.height <= 864.0);
        assert_eq!(fitted.width, 1488.0);
        assert_eq!(fitted.height, 768.0);
    }

    #[test]
    fn saved_window_is_kept_when_it_fits() {
        let fitted = initial_window_size(1600.0, 900.0, 2560.0, 1440.0);
        assert_eq!(fitted.width, 1600.0);
        assert_eq!(fitted.height, 900.0);
    }

    #[test]
    fn size_saved_on_a_larger_display_is_clamped() {
        let fitted = initial_window_size(3840.0, 2160.0, 1920.0, 1080.0);
        assert_eq!(fitted.width, 1872.0);
        assert_eq!(fitted.height, 984.0);
    }

    #[test]
    fn minimum_size_never_exceeds_a_tiny_display() {
        let fitted = initial_window_size(1600.0, 900.0, 640.0, 360.0);
        assert_eq!(fitted.width, 592.0);
        assert_eq!(fitted.height, 264.0);
        assert_eq!(fitted.min_width, 592.0);
        assert_eq!(fitted.min_height, 264.0);
    }
}
