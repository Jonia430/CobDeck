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
//!
//! A machine that *has* a GPU never reports that adapter name, so the policy
//! can also be forced with [`cob_brand::SOFTWARE_RENDER_ENV`]. That is the only
//! way to exercise the software cadence (and the opaque-window switch) on a
//! normal workstation.

use std::sync::OnceLock;
use std::time::Duration;

/// The one log record that names the Direct3D adapter GPUI picked.
const ADAPTER_TARGET: &str = "gpui::platform::windows::directx_devices";

/// The adapter GPUI logged, captured once.
static GPU_NAME: OnceLock<String> = OnceLock::new();

/// Classification of [`GPU_NAME`], resolved once so [`is_software`] stays
/// allocation-free on the per-frame paths that call it.
static ADAPTER_IS_SOFTWARE: OnceLock<bool> = OnceLock::new();

/// The adapter line GPUI emits once, when it creates the renderer.
fn is_adapter_line(level: log::Level, target: &str) -> bool {
    level == log::Level::Info && target == ADAPTER_TARGET
}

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
        // The adapter line is the only source for `is_software()`, and the
        // whole software policy hangs off it. A `RUST_LOG` filter that hides
        // info would silently disable that policy, so this one target is
        // always let through.
        is_adapter_line(metadata.level(), metadata.target()) || self.inner.enabled(metadata)
    }

    fn log(&self, record: &log::Record<'_>) {
        // Check the cheap conditions first: a normal log record must not
        // allocate just to look at the adapter line.
        if is_adapter_line(record.level(), record.target()) && GPU_NAME.get().is_none() {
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
/// rasterizing with WARP, or when the operator forced that policy.
pub(crate) fn is_software() -> bool {
    if let Some(forced) = forced_software() {
        return forced;
    }
    if let Some(classified) = ADAPTER_IS_SOFTWARE.get() {
        return *classified;
    }
    let Some(adapter) = name() else {
        // The renderer has not logged its adapter yet: report the hardware
        // path, but do not cache the guess.
        return false;
    };
    *ADAPTER_IS_SOFTWARE.get_or_init(|| is_software_adapter(adapter))
}

/// The adapter names WARP reports through Direct3D 11.
fn is_software_adapter(adapter: &str) -> bool {
    let adapter = adapter.to_ascii_lowercase();
    adapter.contains("basic render driver") || adapter.contains("basic display adapter")
}

/// The forced value of [`cob_brand::SOFTWARE_RENDER_ENV`], read once.
fn forced_software() -> Option<bool> {
    static FORCED: OnceLock<Option<bool>> = OnceLock::new();
    *FORCED.get_or_init(|| {
        std::env::var(cob_brand::SOFTWARE_RENDER_ENV)
            .ok()
            .map(|value| software_flag(&value))
    })
}

/// How the force flag is read: `0`, `false`, `off` and `no` turn it off, any
/// other value (including an empty one) turns it on. That matches how an
/// operator writes `COBDECK_FORCE_SOFTWARE=1` on a command line.
fn software_flag(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "off" | "no"
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warp_adapter_names_are_recognised() {
        assert!(is_software_adapter("Microsoft Basic Render Driver"));
        assert!(is_software_adapter("Microsoft Basic Display Adapter"));
        assert!(is_software_adapter("MICROSOFT BASIC RENDER DRIVER"));
        assert!(!is_software_adapter("NVIDIA GeForce RTX 4060"));
        assert!(!is_software_adapter("Intel(R) UHD Graphics 770"));
        assert!(!is_software_adapter(""));
    }

    #[test]
    fn the_force_flag_reads_common_falsey_values_as_off() {
        for value in ["0", "false", "FALSE", " off ", "no", "No"] {
            assert!(!software_flag(value), "{value:?} must turn the force off");
        }
        for value in ["1", "true", "on", "yes", ""] {
            assert!(software_flag(value), "{value:?} must turn the force on");
        }
    }

    /// The adapter line must reach the logger even when the environment filters
    /// info records away; the whole software policy depends on it.
    #[test]
    fn the_adapter_line_is_always_enabled() {
        assert!(is_adapter_line(
            log::Level::Info,
            "gpui::platform::windows::directx_devices"
        ));
        assert!(!is_adapter_line(
            log::Level::Debug,
            "gpui::platform::windows::directx_devices"
        ));
        assert!(!is_adapter_line(log::Level::Info, "gpui::window"));
    }
}
