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
//! GPUI logs one `Using GPU:` line per DXGI adapter it *tries*, in enumeration
//! order, and keeps the first one that can create a Direct3D 11 device. The
//! **last** line is therefore the adapter in use: a virtual display adapter
//! such as `Microsoft Hyper-V Video` is enumerated first and fails, and WARP
//! (`Microsoft Basic Render Driver`) follows. Capturing only the first line
//! classified those VMs as hardware, which re-enabled the acrylic window, the
//! motion animations and the 8 ms terminal cadence on a CPU rasterizer.
//!
//! A machine that *has* a GPU never reports those adapter names, so the policy
//! can also be forced with [`cob_brand::SOFTWARE_RENDER_ENV`]. That is the only
//! way to exercise the software cadence (and the opaque-window switch) on a
//! normal workstation.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The one log record that names the Direct3D adapter GPUI picked.
const ADAPTER_TARGET: &str = "gpui::platform::windows::directx_devices";

/// No adapter line seen yet.
const UNKNOWN: u8 = 0;
const HARDWARE: u8 = 1;
const SOFTWARE: u8 = 2;

/// The adapter GPUI logged last, which is the one it kept.
static GPU_NAME: Mutex<Option<String>> = Mutex::new(None);

/// Classification of [`GPU_NAME`] as a byte, so [`is_software`] stays a single
/// relaxed load on the per-frame paths that call it.
static ADAPTER_KIND: AtomicU8 = AtomicU8::new(UNKNOWN);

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
        if is_adapter_line(record.level(), record.target()) {
            let message = record.args().to_string();
            if let Some(name) = message.strip_prefix("Using GPU: ") {
                let name = name.trim();
                if !name.is_empty() {
                    record_adapter(name);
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

/// Remember one `Using GPU:` line. Every line overwrites the previous one
/// because the last adapter GPUI logs is the one it selected; an adapter it
/// rejects is logged before the next candidate is tried.
fn record_adapter(name: &str) {
    let kind = if is_software_adapter(name) {
        SOFTWARE
    } else {
        HARDWARE
    };
    ADAPTER_KIND.store(kind, Ordering::Relaxed);
    if let Ok(mut slot) = GPU_NAME.lock() {
        *slot = Some(name.to_string());
    }
}

/// Adapter GPUI selected, once its renderer has been created.
///
/// Returned by value: the name is only written while GPUI enumerates adapters
/// at startup and is read once for the startup log, so keeping a lock alive
/// for a borrowed string would buy nothing.
pub(crate) fn name() -> Option<String> {
    GPU_NAME.lock().ok().and_then(|slot| slot.clone())
}

/// True when no hardware Direct3D 11 adapter was available and GPUI is
/// rasterizing with WARP, or when the operator forced that policy.
pub(crate) fn is_software() -> bool {
    if let Some(forced) = forced_software() {
        return forced;
    }
    // Until the renderer logs an adapter, report the hardware path. Sessions
    // created after that read the real answer; GPUI enumerates adapters while
    // the platform is created, before the application state exists.
    ADAPTER_KIND.load(Ordering::Relaxed) == SOFTWARE
}

/// The adapters that mean "no hardware rasterizer is in use" through
/// Direct3D 11. They are matched case-insensitively on the DXGI description;
/// a description localized by the display driver would miss here, and the
/// startup log's `renderer: adapter is …` line is what to extend for it.
fn is_software_adapter(adapter: &str) -> bool {
    let adapter = adapter.to_ascii_lowercase();
    [
        "basic render driver",
        "basic display adapter",
        "hyper-v video",
        "remote display adapter",
    ]
    .iter()
    .any(|name| adapter.contains(name))
}

/// The adapter GPUI kept after a sequence of `Using GPU:` lines: only the last
/// candidate can have created the device, because an adapter that fails is
/// logged before the next one is tried.
#[cfg(test)]
fn classify_sequence(names: &[&str]) -> bool {
    names.last().is_some_and(|name| is_software_adapter(name))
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
        assert!(is_software_adapter("Microsoft Hyper-V Video"));
        assert!(is_software_adapter("Microsoft Remote Display Adapter"));
        assert!(!is_software_adapter("NVIDIA GeForce RTX 4060"));
        assert!(!is_software_adapter("Intel(R) UHD Graphics 770"));
        assert!(!is_software_adapter(""));
    }

    /// GPUI logs every adapter it tries and keeps the last one it can create a
    /// device on. A Hyper-V guest enumerates its display adapter first and
    /// falls back to WARP, so the first line is the wrong answer.
    #[test]
    fn the_last_adapter_line_wins() {
        assert!(classify_sequence(&[
            "Microsoft Hyper-V Video",
            "Microsoft Basic Render Driver"
        ]));
        assert!(classify_sequence(&["Microsoft Basic Render Driver"]));
        // A failing WARP candidate followed by a real card is hardware.
        assert!(!classify_sequence(&[
            "Microsoft Basic Render Driver",
            "NVIDIA GeForce RTX 4060"
        ]));
        assert!(!classify_sequence(&[]));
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
