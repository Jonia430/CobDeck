//! Which renderer GPUI selected, and the low-power policy that follows from it.
//!
//! GPUI 0.2.2 on Windows creates a Direct3D 11 device and exposes information
//! about the selected adapter through [`gpui::Window::gpu_specs`]. Its Windows
//! implementation reads `DXGI_ADAPTER_DESC1::Flags`, so
//! [`gpui::GpuSpecs::is_software_emulated`] is the authoritative
//! `DXGI_ADAPTER_FLAG_SOFTWARE` result for the renderer that is actually in
//! use. On a VM or an office PC without a display driver that adapter is WARP
//! (`Microsoft Basic Render Driver`): every pixel is rasterized on the CPU.
//! A full-window redraw can then take tens or hundreds of milliseconds, so
//! publishing up to 125 terminal frames per second only wastes CPU on
//! snapshots the window cannot show.
//!
//! GPUI also logs each `Using GPU:` candidate. A virtual display adapter such
//! as `Microsoft Hyper-V Video` may be rejected before WARP creates the device,
//! so the last line wins. Those names remain a fallback for platforms where
//! `gpu_specs()` is unavailable; virtual adapters that Direct3D can use are
//! still classified by name.
//!
//! A machine that *has* a GPU never reports that adapter name, so the policy
//! can also be forced with [`cob_brand::SOFTWARE_RENDER_ENV`]. That is the only
//! way to exercise the software frame cadence on a normal workstation. The
//! window material is deliberately not part of this policy: the backdrop is
//! composited by DWM/window server, not by the renderer.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The one log record that names the Direct3D adapter GPUI picked.
const ADAPTER_TARGET: &str = "gpui::platform::windows::directx_devices";

/// No renderer information seen yet.
const UNKNOWN: u8 = 0;
const HARDWARE: u8 = 1;
const SOFTWARE: u8 = 2;

/// The selected adapter, first from GPUI's log and then from the renderer's
/// exact diagnostic when the window exists.
static GPU_NAME: Mutex<Option<String>> = Mutex::new(None);

/// Classification of [`GPU_NAME`] as a byte, so [`is_software`] stays a single
/// relaxed load on the per-frame paths that call it.
static ADAPTER_KIND: AtomicU8 = AtomicU8::new(UNKNOWN);
static WINDOW_OBSERVED: AtomicBool = AtomicBool::new(false);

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

/// Remember one `Using GPU:` candidate. Every line overwrites the previous one
/// because GPUI keeps the first adapter that can create a Direct3D 11 device;
/// rejected candidates are logged before the next one is tried.
fn record_adapter(name: &str) {
    record_classification(name, is_software_adapter(name));
}

/// Read the renderer's own adapter information. GPUI's Windows backend computes
/// `is_software_emulated` from the selected adapter's DXGI flags, avoiding a
/// second enumeration and localized-description matching. This runs while the
/// root app is constructed, before its first session or material decision.
pub(crate) fn observe_window(window: &gpui::Window) {
    if WINDOW_OBSERVED.load(Ordering::Relaxed) {
        return;
    }
    let Some(specs) = window.gpu_specs() else {
        return;
    };
    let software = is_software_renderer(&specs);
    record_classification(&specs.device_name, software);
    WINDOW_OBSERVED.store(true, Ordering::Relaxed);
}

fn record_classification(name: &str, software: bool) {
    ADAPTER_KIND.store(
        if software { SOFTWARE } else { HARDWARE },
        Ordering::Relaxed,
    );
    if let Ok(mut slot) = GPU_NAME.lock() {
        *slot = Some(name.to_string());
    }
}

/// Adapter GPUI selected, once its renderer has been created.
pub(crate) fn name() -> Option<String> {
    GPU_NAME.lock().ok().and_then(|slot| slot.clone())
}

/// True when no hardware Direct3D 11 adapter was available and GPUI is
/// rasterizing with WARP, or when the operator forced that policy.
pub(crate) fn is_software() -> bool {
    if let Some(forced) = forced_software() {
        return forced;
    }
    // Until GPUI reports a renderer, report the hardware path. The window and
    // its renderer exist before `CobDeckApp::build` reads this value.
    ADAPTER_KIND.load(Ordering::Relaxed) == SOFTWARE
}

fn is_software_renderer(specs: &gpui::GpuSpecs) -> bool {
    specs.is_software_emulated || is_software_adapter(&specs.device_name)
}

/// Virtual adapter names that indicate CPU rendering even when their DXGI
/// software flag is absent. The exact selected-adapter flag remains primary.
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

/// The adapter GPUI kept after a sequence of `Using GPU:` lines. Only the last
/// candidate can have created the device.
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

    #[test]
    fn renderer_dxgi_flag_is_authoritative_for_warp() {
        let warp = gpui::GpuSpecs {
            is_software_emulated: true,
            device_name: "Localized Microsoft Software Adapter".to_string(),
            ..gpui::GpuSpecs::default()
        };
        let hardware = gpui::GpuSpecs {
            is_software_emulated: false,
            device_name: "NVIDIA GeForce RTX 4060".to_string(),
            ..gpui::GpuSpecs::default()
        };
        assert!(is_software_renderer(&warp));
        assert!(!is_software_renderer(&hardware));
    }

    #[test]
    fn virtual_adapter_names_remain_a_fallback() {
        assert!(classify_sequence(&[
            "Microsoft Hyper-V Video",
            "Microsoft Basic Render Driver"
        ]));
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
