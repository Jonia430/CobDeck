//! The translucent-window backdrop, chosen per operating system.
//!
//! A theme only declares `[material]`: how the frost is painted is a platform
//! decision, exactly like a UI toolkit that switches between DWM Mica/acrylic
//! and older APIs depending on the Windows build.
//!
//! - Windows 11 22H2+ (build 22621+): the DWM system backdrop
//!   (`DWMWA_SYSTEMBACKDROP_TYPE`), the call WinUI and Tauri make. The GPU
//!   composites it and the window keeps the opaque flip path. The user can ask
//!   for the legacy accent-policy acrylic instead (`clear_acrylic`): it passes
//!   no tint, so it is clearer, at the cost of leaving the flip path.
//! - Windows 10 1809+ (build 17763+): the legacy accent policy GPUI
//!   implements (`ACCENT_ENABLE_ACRYLICBLURBEHIND`), the only option there.
//! - macOS: GPUI's `NSVisualEffectView` vibrancy.
//! - Anything else: the window stays opaque.
//!
//! [`apply`] reports whether the window is translucent afterwards, so the
//! chrome can fall back to opaque planes when the platform says no.
//!
//! [`material_support`] answers the same question before a window exists, so
//! Settings can disable the switch on a machine that can never show the
//! frost instead of letting the user flip a switch that does nothing.

use gpui::Window;

/// Which implementation the current platform ends up using. Kept for logging
/// and for the settings page; the painting code only cares about [`apply`].
///
/// One variant is never constructed on another platform (vibrancy on Windows,
/// the accent policy on macOS), so dead-code analysis is off for this enum.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backdrop {
    /// Windows 11 22H2+: DWM system backdrop.
    SystemBackdrop,
    /// Windows 10 1809+: legacy accent policy.
    LegacyAccent,
    /// macOS: `NSVisualEffectView`.
    Vibrancy,
    /// No translucent backdrop.
    Solid,
}

/// Turn the translucent backdrop on or off. `clear` selects the legacy
/// acrylic on Windows 11 (no tint, clearer) instead of the DWM system
/// backdrop; it is ignored on Windows 10 and on other platforms. Returns
/// whether the window is translucent afterwards; a `false` result means the
/// chrome must paint opaque planes. The path actually taken is logged once per
/// change.
pub(crate) fn apply(window: &Window, on: bool, clear: bool) -> bool {
    platform_apply(window, on, clear)
}

/// The backend this platform uses.
pub(crate) fn backend() -> Backdrop {
    #[cfg(target_os = "windows")]
    {
        // `DWMWA_SYSTEMBACKDROP_TYPE` is Windows 11 22H2 (22621); Windows 11
        // 21H2 is build 22000 and rejects it.
        if windows::build() >= 22_621 {
            Backdrop::SystemBackdrop
        } else if windows::build() >= 17_763 {
            Backdrop::LegacyAccent
        } else {
            Backdrop::Solid
        }
    }
    #[cfg(target_os = "macos")]
    {
        Backdrop::Vibrancy
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Backdrop::Solid
    }
}

/// Whether this machine can show the frosted window.
///
/// `false` is a lasting condition of this machine (no compositor blur, or WARP
/// software rendering), so Settings disables the switch there instead of
/// letting the user flip a setting that cannot do anything.
pub(crate) fn material_support() -> bool {
    support_for(backend(), crate::gpu::is_software())
}

/// The decision for one (backend, renderer) pair. Pure so it can be tested
/// without a live window; [`material_support`] supplies the live pair.
fn support_for(backend: Backdrop, software: bool) -> bool {
    backend != Backdrop::Solid && !software
}

#[cfg(target_os = "windows")]
fn platform_apply(window: &Window, on: bool, clear: bool) -> bool {
    if !on {
        clear_backdrops(window);
        log::info!("backdrop: solid");
        return false;
    }
    match backend() {
        Backdrop::SystemBackdrop => {
            // Clear whichever acrylic was in use before: the two paths stack
            // otherwise, and a leftover accent policy would tint the DWM
            // backdrop.
            clear_backdrops(window);
            if clear {
                window.set_background_appearance(gpui::WindowBackgroundAppearance::Blurred);
                log::info!("backdrop: legacy acrylic (clear) on");
                return true;
            }
            if windows::system_backdrop(window, true) {
                log::info!("backdrop: DWM system backdrop on");
                return true;
            }
            // A DWM call can still be rejected (remote session, composition
            // disabled); the accent policy below is the safe fallback.
            log::warn!("backdrop: DWM rejected the system backdrop; using the accent policy");
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Blurred);
            true
        }
        Backdrop::LegacyAccent => {
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Blurred);
            log::info!("backdrop: legacy accent policy on");
            true
        }
        _ => {
            log::info!("backdrop: solid");
            false
        }
    }
}

/// Disable both Windows acrylic paths. DWM's system backdrop and the legacy
/// accent policy are independent attributes; whichever one was on must be
/// cleared before the other is set (and on a switch back to solid).
#[cfg(target_os = "windows")]
fn clear_backdrops(window: &Window) {
    if windows::build() >= 22_621 {
        windows::system_backdrop(window, false);
    }
    window.set_background_appearance(gpui::WindowBackgroundAppearance::Opaque);
}

#[cfg(target_os = "macos")]
fn platform_apply(window: &Window, on: bool, _clear: bool) -> bool {
    window.set_background_appearance(if on {
        gpui::WindowBackgroundAppearance::Blurred
    } else {
        gpui::WindowBackgroundAppearance::Opaque
    });
    log::info!("backdrop: vibrancy {}", if on { "on" } else { "solid" });
    on
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_apply(_window: &Window, on: bool, _clear: bool) -> bool {
    if on {
        log::info!("backdrop: this platform has no backdrop; the window stays solid");
    }
    false
}

#[cfg(target_os = "windows")]
mod windows {
    use std::ffi::c_void;

    use gpui::Window;
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::Foundation::{HWND, NTSTATUS};
    use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows_sys::Win32::UI::Controls::MARGINS;

    /// Dark window frame (titlebar border, caption text); we draw our own
    /// titlebar, but DWM still paints the 1px outer border.
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    /// `DWMWA_SYSTEMBACKDROP_TYPE`, Windows 11 22H2+.
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    const DWMSBT_NONE: i32 = 1;
    /// Acrylic; `DWMSBT_MAINWINDOW` (2) is Mica, which samples the wallpaper
    /// only and disappears on an occluded window.
    const DWMSBT_TRANSIENTWINDOW: i32 = 3;

    /// The Windows build number, or `0` when it cannot be read. Read once;
    /// the value cannot change while the process runs.
    pub(super) fn build() -> u32 {
        static BUILD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *BUILD.get_or_init(|| {
            let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
            info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
            let status: NTSTATUS = unsafe { RtlGetVersion(&mut info) };
            if status == 0 { info.dwBuildNumber } else { 0 }
        })
    }

    fn hwnd(window: &Window) -> Option<HWND> {
        // `Window` has an inherent `window_handle()` that returns GPUI's own
        // handle type, so the raw-window-handle trait has to be named here.
        let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
            _ => None,
        }
    }

    fn set_attribute(hwnd: HWND, attribute: u32, value: i32) -> bool {
        let result = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                &value as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            )
        };
        result >= 0
    }

    /// Apply the DWM system backdrop. Returns `false` when the OS rejects the
    /// call, in which case the caller falls back to the accent policy.
    pub(super) fn system_backdrop(window: &Window, on: bool) -> bool {
        let Some(hwnd) = hwnd(window) else {
            return false;
        };
        let backdrop = if on {
            DWMSBT_TRANSIENTWINDOW
        } else {
            DWMSBT_NONE
        };
        if !set_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop) {
            return false;
        }
        // The backdrop only covers the frame unless the client area is treated
        // as part of it; a negative margin means "the whole window".
        let margins = if on {
            MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            }
        } else {
            MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            }
        };
        unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };
        set_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_platform_without_a_backdrop_is_unsupported() {
        assert!(!support_for(Backdrop::Solid, false));
        assert!(!support_for(Backdrop::Solid, true));
    }

    #[test]
    fn a_software_renderer_never_gets_the_frosted_window() {
        for backend in [
            Backdrop::SystemBackdrop,
            Backdrop::LegacyAccent,
            Backdrop::Vibrancy,
        ] {
            assert!(!support_for(backend, true));
            assert!(support_for(backend, false));
        }
    }
}
