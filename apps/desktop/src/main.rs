#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod backdrop;
mod clipboard;
mod command_history;
mod find;
mod fonts;
mod fs_service;
mod gpu;
mod image_cache;
mod markdown;
mod perf;
mod platform;
mod runtime;
mod storage;
mod syntax;
mod theme;
mod ui;

use gpui::{AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};

const DEFAULT_WINDOW_WIDTH: f32 = 1520.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 880.0;
/// Bump when the first-run window size changes. A saved window size from an
/// older version is dropped once so the new default is visible; a size the
/// user chose after that reseed is kept.
const WINDOW_SIZE_VERSION: u32 = 1;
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

/// Preferred window size when there is no saved one: the workbench size that
/// `scripts/dev.ps1` uses, not a fraction of a large display. The display
/// arguments remain so every window-opening path shares this signature; the
/// clamp in [`initial_window_size`] still shrinks it for a small screen.
pub(crate) fn default_window_size(_display_width: f32, _display_height: f32) -> (f32, f32) {
    (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
}

/// Panics raised inside GPUI/Win32 callbacks abort the process, and a GUI
/// process has no console, so keep the message and a backtrace on disk.
fn install_panic_hook() {
    let path = storage::runtime_file("panic.log");
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write as _;
        let message = format!("{info}");
        let backtrace = std::backtrace::Backtrace::force_capture();
        eprintln!("{message}\n{backtrace}");
        if let Some(path) = &path
            && let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        {
            let seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            let _ = writeln!(
                file,
                "=== panic at unix {seconds} ===\n{message}\n{backtrace}\n"
            );
        }
    }));
}

fn init_logging() {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Some(path) = storage::runtime_file(cob_brand::LOG_FILE)
        && let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
    {
        builder.target(env_logger::Target::Pipe(Box::new(file)));
    }
    // Wrap the real logger so `gpu` can capture GPUI's adapter line; every
    // other record is forwarded unchanged.
    let logger = gpu::GpuLogger::new(Box::new(builder.build()));
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        // `env_logger` still applies its own filter; the global level must not
        // discard records before they reach it.
        log::set_max_level(log::LevelFilter::Trace);
    }
}

fn main() {
    enable_dpi_awareness();
    install_panic_hook();
    init_logging();
    // Remote images are decoded from temp copies; drop the ones no tab can
    // still be showing so the directory does not grow forever.
    image_cache::prune(&image_cache::dir(), image_cache::MAX_AGE);

    gpui_platform::application().run(|cx| {
        // The Markdown preview renders through `gpui_base::text::TextView`
        // (KIT-1), which needs the component library's globals (its Theme,
        // state registry and reduced-motion switch) installed before the
        // first window opens.
        gpui_base::init(cx);
        fonts::install(cx);
        let state_path = app::default_state_path();
        let detection_dir = std::env::var_os(cob_brand::AGENT_DETECTION_DIR_ENV)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| storage::agent_detection_dir(&state_path));
        cob_agent::configure_manifest_dir(Some(detection_dir));
        let settings_path = cob_config::settings_path(&state_path);
        let mut settings = cob_config::AppSettings::load_or_default(&settings_path);
        let display = Bounds::maximized(None, cx);
        let display_width = f32::from(display.size.width);
        let display_height = f32::from(display.size.height);
        // A saved size from an older default would hide the current one. Drop
        // it once per window-size version; a size the user chooses afterwards
        // is kept because the version is recorded with it.
        if settings.window_size_version < WINDOW_SIZE_VERSION {
            settings.window_size_seeded = true;
            settings.window_width = None;
            settings.window_height = None;
            settings.window_size_version = WINDOW_SIZE_VERSION;
            let _ = settings.save(&settings_path);
        }
        let compact = std::env::var_os(cob_brand::COMPACT_WINDOW_ENV).is_some();
        let (width, height) = if compact {
            (960.0, 600.0)
        } else {
            match (settings.window_width, settings.window_height) {
                (Some(width), Some(height)) => (width, height),
                _ => default_window_size(display_width, display_height),
            }
        };
        let fitted = initial_window_size(width, height, display_width, display_height);
        if compact {
            log::info!(
                "window: compact test size via {}",
                cob_brand::COMPACT_WINDOW_ENV
            );
        }
        let bounds = Bounds::centered(None, size(px(fitted.width), px(fitted.height)), cx);
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        // Reopen the previous mode. A remote session first shows a loading
        // window, reconnects with the saved credentials, then replaces itself
        // with the remote window for that host.
        let last_session = app::load_last_session(&state_path);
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
            move |window, cx| {
                cx.new(|cx| match &last_session {
                    Some(app::LastSession::Remote {
                        user,
                        host,
                        port,
                        hosts,
                    }) => app::CobDeckApp::new_restoring_remote(
                        window,
                        cx,
                        user.clone(),
                        host.clone(),
                        *port,
                        hosts.clone(),
                    ),
                    _ => app::CobDeckApp::new(window, cx, true),
                })
            },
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
    fn default_window_is_a_workbench_not_a_fraction_of_the_display() {
        // The size `scripts/dev.ps1` opens at, independent of display size.
        assert_eq!(default_window_size(3840.0, 2160.0), (1520.0, 880.0));
        assert_eq!(default_window_size(1280.0, 720.0), (1520.0, 880.0));
    }

    #[test]
    fn a_new_window_size_version_reseeds_the_saved_size() {
        // The check in `run` resets a saved size when this is below the
        // current version; the field defaults to 0 so an old settings file
        // takes the reset once.
        let settings = cob_config::AppSettings::default();
        assert!(settings.window_size_version < WINDOW_SIZE_VERSION);
    }

    #[test]
    fn default_window_fits_1080p_at_125_percent_scaling() {
        // 1920x1080 at 125% exposes 1536x864 logical pixels; the default is
        // clamped to the screen minus the window margins.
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
