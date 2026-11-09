//! Which renderer GPUI selected, and the low-power policy that follows from it.
//!
//! GPUI 0.2.2 on Windows creates a Direct3D 11 device and logs the adapter it
//! picked. On a VM or an office PC without a display driver that adapter is
//! WARP (`Microsoft Basic Render Driver`): every pixel is rasterized on the
//! CPU. A full-window redraw can then take tens or hundreds of milliseconds,
//! so publishing up to 125 terminal frames per second only wastes CPU on
//! snapshots the window cannot show. The adapter name is only available from
//! GPUI's log record, so the logger installed at startup captures it and the
//! app reads the result when it configures new sessions.

use std::sync::OnceLock;
use std::time::Duration;

/// The adapter GPUI logged, captured once.
static GPU_NAME: OnceLock<String> = OnceLock::new();

/// Logger that records GPUI's adapter line and forwards every record to the
/// real logger. A plain `env_logger` is installed underneath.
pub(crate) struct GpuLogger {
    inner: Box<dyn log::Log>,
}

impl GpuLogger {
    pub(crate) fn new(inner: Box<dyn log::Log>) -> Self {
        Self { inner }
    }
}

impl log::Log for GpuLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.inner.enabled(metadata)
    }

    fn log(&self, record: &log::Record<'_>) {
        // Check the cheap conditions first: a normal log record must not
        // allocate just to look at the adapter line.
        if record.level() == log::Level::Info
            && record.target() == "gpui::platform::windows::directx_devices"
            && GPU_NAME.get().is_none()
        {
            let message = record.args().to_string();
            if let Some(name) = message.strip_prefix("Using GPU: ") {
                let name = name.trim();
                if !name.is_empty() {
                    let _ = GPU_NAME.set(name.to_string());
                    self.inner.log(
                        &log::Record::builder()
                            .args(format_args!("renderer: adapter is {name}"))
                            .level(log::Level::Info)
                            .target("cobdeck::gpu")
                            .build(),
                    );
                }
            }
        }
        self.inner.log(record);
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

/// Adapter GPUI selected, once its renderer has been created.
pub(crate) fn name() -> Option<&'static str> {
    GPU_NAME.get().map(String::as_str)
}

/// True when no hardware Direct3D 11 adapter was available and GPUI is
/// rasterizing with WARP.
pub(crate) fn is_software() -> bool {
    name().is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        name.contains("basic render driver") || name.contains("basic display adapter")
    })
}

/// Minimum gap between terminal frames for this renderer. Frames are
/// latest-wins: a slower cadence only drops intermediate pictures, never
/// bytes. 30 fps keeps typing responsive while leaving the CPU to the software
/// rasterizer, ConPTY and the shell.
pub(crate) fn frame_interval() -> Duration {
    if is_software() {
        Duration::from_millis(33)
    } else {
        Duration::from_millis(8)
    }
}
