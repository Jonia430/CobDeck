//! The translucent-window backdrop, chosen per operating system.
//!
//! A theme only declares `[material]`: how the frost is painted is a platform
//! decision, exactly like a UI toolkit that switches between DWM Mica/acrylic
//! and older APIs depending on the Windows build.
//!
//! - Windows 11 22H2+ (build 22621+): the legacy accent-policy acrylic is the
//!   default (`clear_acrylic`); it passes a 1/255 tint, so the desktop shows
//!   through almost uncoloured, and it has no activation state — an unfocused
//!   window keeps its frost, as ELYTerminal does. Turning `clear_acrylic` off
//!   selects the DWM system backdrop (`DWMWA_SYSTEMBACKDROP_TYPE`), the call
//!   WinUI and Tauri make: the GPU composites it and the window keeps the
//!   opaque flip path, at the cost of Windows swapping the material for a
//!   solid colour whenever the window is inactive.
//! - Windows 10 1809+ (build 17763+): the legacy accent policy GPUI
//!   implements (`ACCENT_ENABLE_ACRYLICBLURBEHIND`), the only option there.
//!   That DWM re-samples an acrylic window's blur at every step of a move or
//!   resize, so the window trails the pointer; the window procedure is
//!   subclassed to draw clear while `WM_ENTERSIZEMOVE` is in force and restore
//!   the acrylic when the move ends — the same fix ELYTerminal carries.
//! - macOS: GPUI's `NSVisualEffectView` vibrancy.
//! - Anything else: the window stays opaque.
//!
//! `blur` separates the two translucent looks ELYTerminal exposes: on keeps the
//! platform's blur material, off leaves clear glass where only the opacity
//! slider decides what shows through. The window is translucent either way;
//! only the compositor material differs.
//!
//! The backdrop is painted behind the window, so it only shows through where
//! the frame is transparent. gpui-fast derives the renderer's clear colour from
//! `WindowBackgroundAppearance` (`Opaque` clears to white, anything else to
//! transparent) and re-pointed `Blurred` at the DWM system backdrop, so every
//! translucent mode must leave the appearance non-`Opaque` — otherwise the
//! white clear covers the material — and the untinted legacy acrylic has to be
//! applied here instead of being requested through GPUI.
//!
//! [`apply`] reports whether the window is translucent afterwards, so the
//! chrome can fall back to opaque planes when the platform says no.
//!
//! [`material_support`] answers the same question before a window exists, so
//! Settings can disable the switch on a platform that has no backdrop instead
//! of letting the user flip a switch that does nothing. The renderer is not
//! part of that answer: DWM composites the material, so acrylic works on a
//! WARP (software-rendered) machine too — it only costs more, and turning the
//! switch off is the user's escape hatch.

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

/// Turn the translucent window on or off. `blur` keeps the platform's blur
/// material; off leaves clear translucency with no compositor blur (the
/// opacity slider alone decides what shows through). `clear` selects the
/// legacy acrylic on Windows 11 — a 1/255 tint that keeps frosting an inactive
/// window — instead of the DWM system backdrop; it is on by default in
/// `AppSettings` and ignored on Windows 10, on other platforms, and while
/// `blur` is off. Returns whether the window is translucent afterwards; a `false`
/// result means the chrome must paint opaque planes. The path actually taken is
/// logged once per change.
pub(crate) fn apply(window: &Window, on: bool, clear: bool, blur: bool) -> bool {
    platform_apply(window, on, clear, blur)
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

/// Whether this platform can show the translucent window (blurred or clear).
///
/// `false` is a lasting condition of the platform (no compositor backdrop, as
/// on Linux today), so Settings disables the switch there instead of letting
/// the user flip a setting that cannot do anything. A software renderer is
/// deliberately *not* part of this decision: the blur is composited by DWM or
/// the window server, not by GPUI, so the material still appears on a WARP
/// machine (ELYTerminal does the same). It costs a full-window composite per
/// frame there, which is why the switch exists — the user turns it off.
pub(crate) fn material_support() -> bool {
    support_for(backend())
}

/// The decision for one backend. Pure so it can be tested without a live
/// window; [`material_support`] supplies the live backend.
fn support_for(backend: Backdrop) -> bool {
    backend != Backdrop::Solid
}

#[cfg(target_os = "windows")]
fn platform_apply(window: &Window, on: bool, clear: bool, blur: bool) -> bool {
    let applied = apply_material(window, on, clear, blur);
    // Windows 10 re-samples an acrylic window's blur at each step of a move or
    // resize and the window trails the pointer; `set_blurred` lets the window
    // procedure fall back to clear glass while `WM_ENTERSIZEMOVE` is in force.
    // It is a no-op on Windows 11, where moving is fast, and when `blur` is off.
    windows::set_blurred(window, applied && on && blur);
    applied
}

#[cfg(target_os = "windows")]
fn apply_material(window: &Window, on: bool, clear: bool, blur: bool) -> bool {
    if !on {
        clear_backdrops(window);
        log::info!("backdrop: solid");
        return false;
    }
    if !blur {
        // Clear glass: no DWM backdrop and no accent blur. A transparent
        // appearance keeps the frame's clear colour transparent, so the alpha
        // planes show the desktop at the opacity the user chose. On Windows 11
        // the system backdrop has to be dropped first; `Transparent` already
        // clears any accent policy on the gpui side.
        window.set_background_appearance(gpui::WindowBackgroundAppearance::Transparent);
        if windows::build() >= 22_621 {
            windows::system_backdrop(window, false);
        }
        log::info!("backdrop: clear (no blur) on");
        return true;
    }
    match backend() {
        Backdrop::SystemBackdrop => {
            if clear {
                // The system backdrop is always tinted; the legacy accent
                // policy at a 1/255 tint is the clearer material. A transparent
                // appearance both clears the frame to transparent and drops the
                // accent policy, then the DWM backdrop goes back to none (it
                // also restores the frame margin) before the accent is applied
                // here — gpui-fast's `Blurred` now means the tinted system
                // backdrop, so it cannot request the old acrylic.
                window.set_background_appearance(gpui::WindowBackgroundAppearance::Transparent);
                windows::system_backdrop(window, false);
                if windows::legacy_acrylic(window) {
                    log::info!("backdrop: legacy acrylic (clear) on");
                    return true;
                }
                log::warn!(
                    "backdrop: the legacy acrylic is unavailable; using the system backdrop"
                );
                window.set_background_appearance(gpui::WindowBackgroundAppearance::Blurred);
                let applied = windows::system_backdrop(window, true);
                log::info!(
                    "backdrop: DWM system backdrop {}",
                    if applied { "on" } else { "rejected" }
                );
                return applied;
            }
            // `Blurred` is what applies the DWM acrylic on the gpui side, and
            // any non-`Opaque` appearance keeps the frame's clear colour
            // transparent. `Opaque` would clear the frame to white and cover
            // the backdrop, which is exactly what the DWM attribute alone did.
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Blurred);
            if windows::system_backdrop(window, true) {
                log::info!("backdrop: DWM system backdrop on");
                return true;
            }
            // A DWM call can still be rejected (remote session, composition
            // disabled); the accent policy below is the safe fallback. Clear
            // the backdrop first so a half-applied one cannot stack with it.
            log::warn!("backdrop: DWM rejected the system backdrop; using the accent policy");
            windows::system_backdrop(window, false);
            let applied = windows::legacy_acrylic(window);
            if !applied {
                log::warn!("backdrop: no Windows material is available");
            }
            applied
        }
        Backdrop::LegacyAccent => {
            // Below Windows 11 22H2 gpui-fast's `Blurred` is the accent policy
            // itself, and it also clears the frame to transparent.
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
fn platform_apply(window: &Window, on: bool, _clear: bool, blur: bool) -> bool {
    window.set_background_appearance(match (on, blur) {
        (false, _) => gpui::WindowBackgroundAppearance::Opaque,
        (true, true) => gpui::WindowBackgroundAppearance::Blurred,
        (true, false) => gpui::WindowBackgroundAppearance::Transparent,
    });
    log::info!(
        "backdrop: {}",
        match (on, blur) {
            (false, _) => "solid",
            (true, true) => "vibrancy on",
            (true, false) => "clear (no blur) on",
        }
    );
    on
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_apply(_window: &Window, on: bool, _clear: bool, _blur: bool) -> bool {
    if on {
        log::info!("backdrop: this platform has no backdrop; the window stays solid");
    }
    false
}

#[cfg(target_os = "windows")]
mod windows {
    use std::{collections::HashMap, ffi::c_void, sync::Mutex};

    use gpui::Window;
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, NTSTATUS, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows_sys::Win32::UI::Controls::MARGINS;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, GetPropW, RemovePropW, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetPropW, SetWindowLongPtrW,
        SetWindowPos, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY, WNDPROC,
    };
    use windows_sys::core::{PCSTR, PCWSTR};
    use windows_sys::w;

    /// Dark window frame (titlebar border, caption text); we draw our own
    /// titlebar, but DWM still paints the 1px outer border.
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    /// `DWMWA_SYSTEMBACKDROP_TYPE`, Windows 11 22H2+.
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    const DWMSBT_NONE: i32 = 1;
    /// Acrylic; `DWMSBT_MAINWINDOW` (2) is Mica, which samples the wallpaper
    /// only and disappears on an occluded window.
    const DWMSBT_TRANSIENTWINDOW: i32 = 3;

    /// Windows 11's first build, whose DWM moves an acrylic window as fast as a
    /// clear one. Windows 10 re-samples the blur at every step of a move and
    /// trails the pointer, so only older builds need the move handling.
    const ELEVEN: u32 = 22_000;

    /// gpui's window procedure for each window we subclassed, which our
    /// procedure passes every other message on to. Keyed by `HWND` because
    /// every window has its own.
    static GPUI: Mutex<Option<HashMap<isize, WNDPROC>>> = Mutex::new(None);

    /// A window's property while it is blurred, which its moves read. These
    /// are arbitrary per-process markers, so they carry no product name.
    const BLURRED: PCWSTR = w!("BackdropBlurred");
    /// A window's property while it moves or sizes, which a blur change reads.
    const MOVING: PCWSTR = w!("BackdropMoving");

    /// The legacy accent policies: acrylic for a blurred window, clear glass
    /// while it moves (a clear window's DWM move is fast).
    const ACRYLIC: u32 = 4;
    const CLEAR: u32 = 2;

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

    /// Note whether the window is blurred, so its moves can fall back to clear
    /// glass while it moves. Windows 11 and later need nothing; the window
    /// procedure is installed on the older builds only, where acrylic moves
    /// slowly.
    pub(super) fn set_blurred(window: &Window, on: bool) {
        let build = build();
        if build == 0 || build >= ELEVEN {
            return;
        }
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        install(hwnd);
        if !on {
            // SAFETY: the window belongs to this process and the property name
            // is one we set.
            unsafe { RemovePropW(hwnd, BLURRED) };
            return;
        }
        // SAFETY: as above; `1` is a non-null marker, not an owned pointer.
        if unsafe { SetPropW(hwnd, BLURRED, 1 as _) } == 0 {
            log::error!("backdrop: the window's blurred mark does not set");
        }
        // Blur turned on mid-move: `moving` already chose clear glass for this
        // move, and the acrylic comes back when it ends.
        if !unsafe { GetPropW(hwnd, MOVING) }.is_null() {
            accent(hwnd, CLEAR);
        }
    }

    /// Subclass `hwnd` once, remembering gpui's procedure to chain to.
    fn install(hwnd: HWND) {
        let mut gpui = GPUI.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let procedures = gpui.get_or_insert_with(HashMap::new);
        if procedures.contains_key(&(hwnd as isize)) {
            return;
        }
        // SAFETY: the window belongs to this process; the return value is the
        // procedure that was installed, which `moving` calls back into.
        let previous =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, moving as *const () as isize) };
        if previous == 0 {
            log::error!("backdrop: the window's procedure does not read");
            return;
        }
        // SAFETY: `SetWindowLongPtrW` returns the previous `GWLP_WNDPROC` value,
        // which is a window procedure by contract.
        procedures.insert(hwnd as isize, unsafe {
            std::mem::transmute::<isize, WNDPROC>(previous)
        });
        log::info!("backdrop: Windows 10 clears the acrylic while the window moves");
    }

    /// The window's procedure on Windows 10: a blurred window clears its
    /// acrylic while it moves or sizes; every other message is gpui's.
    ///
    /// SAFETY: called by the window manager with the window's own `HWND`.
    unsafe extern "system" fn moving(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let original = GPUI
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
            .and_then(|procedures| procedures.get(&(hwnd as isize)).copied());
        let Some(original) = original else {
            // SAFETY: nothing to chain to, so the default procedure answers.
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        };
        // SAFETY: the property name is one we set and the window is live.
        let blurred = !unsafe { GetPropW(hwnd, BLURRED) }.is_null();
        match message {
            WM_ENTERSIZEMOVE => {
                // SAFETY: as above; `1` is only a marker.
                if unsafe { SetPropW(hwnd, MOVING, 1 as _) } == 0 {
                    log::error!("backdrop: the window's moving mark does not set");
                }
                if blurred {
                    accent(hwnd, CLEAR);
                }
            }
            WM_EXITSIZEMOVE => {
                // SAFETY: the moving mark is one we set.
                unsafe { RemovePropW(hwnd, MOVING) };
                if blurred {
                    accent(hwnd, ACRYLIC);
                    // DWM keeps the clear frame until it hears of a new one.
                    let flags =
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
                    // SAFETY: the window is live; the size and position are
                    // untouched, only the frame change is requested.
                    if unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, flags) } == 0 {
                        log::error!("backdrop: DWM hears of no new frame after the move");
                    }
                }
            }
            WM_NCDESTROY => {
                // SAFETY: the properties are ours and the window is going away.
                unsafe {
                    RemovePropW(hwnd, BLURRED);
                    RemovePropW(hwnd, MOVING);
                }
                if let Some(procedures) = GPUI
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .as_mut()
                {
                    procedures.remove(&(hwnd as isize));
                }
            }
            _ => {}
        }
        // SAFETY: `original` is gpui's procedure for this window; the arguments
        // are the ones the window manager passed in.
        unsafe { CallWindowProcW(original, hwnd, message, wparam, lparam) }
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

    /// The legacy acrylic (`ACCENT_ENABLE_ACRYLICBLURBEHIND`, an undocumented
    /// `user32` API) that the pre-gpui-fast build got from
    /// `WindowBackgroundAppearance::Blurred`. gpui-fast now maps `Blurred` to
    /// the tinted DWM system backdrop, so the clear variant — a 1/255 black
    /// tint, i.e. frost without colour — is applied directly. Returns `false`
    /// when the call is unavailable or rejected.
    pub(super) fn legacy_acrylic(window: &Window) -> bool {
        let Some(hwnd) = hwnd(window) else {
            return false;
        };
        accent(hwnd, ACRYLIC)
    }

    /// Set the legacy accent policy on `hwnd`; `false` when unavailable or
    /// rejected. `ACRYLIC` frosts what is behind the window at a 1/255 tint;
    /// `CLEAR` drops the blur, which is what a Windows 10 move falls back to.
    fn accent(hwnd: HWND, state: u32) -> bool {
        const WCA_ACCENT_POLICY: u32 = 0x13;
        /// `(a << 24) | (b << 16) | (g << 8) | r`: black at 1/255 alpha. A
        /// zero alpha would make DWM drop the acrylic entirely.
        const CLEAR_TINT: u32 = 1 << 24;

        #[repr(C)]
        struct AccentPolicy {
            accent_state: u32,
            accent_flags: u32,
            gradient_color: u32,
            animation_id: u32,
        }
        #[repr(C)]
        struct WindowCompositionAttribData {
            attrib: u32,
            data: *mut c_void,
            size: usize,
        }
        type SetWindowCompositionAttribute =
            unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;

        // SAFETY: user32 is loaded in every GUI process. The procedure name
        // exists since Windows 7; a missing export is handled as unavailable.
        let procedure = unsafe {
            let user32 = GetModuleHandleA(c"user32.dll".as_ptr() as PCSTR);
            if user32.is_null() {
                None
            } else {
                GetProcAddress(user32, c"SetWindowCompositionAttribute".as_ptr() as PCSTR)
            }
        };
        let Some(procedure) = procedure else {
            log::warn!("backdrop: SetWindowCompositionAttribute is unavailable");
            return false;
        };
        // SAFETY: the address resolved from that exact name on user32, and the
        // declared signature is the one the API takes.
        let set: SetWindowCompositionAttribute = unsafe { std::mem::transmute(procedure) };

        let acrylic = state == ACRYLIC;
        let policy = AccentPolicy {
            accent_state: state,
            // Acrylic takes no flags, like the old GPUI implementation: the
            // frost must not be tied to window activation. The clear gradient
            // uses the same flags ELYTerminal uses for its move fallback.
            accent_flags: if acrylic { 0 } else { 2 },
            gradient_color: if acrylic { CLEAR_TINT } else { 0 },
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            data: &policy as *const AccentPolicy as *mut c_void,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        // SAFETY: `hwnd` belongs to this window and `data` points at a live
        // `AccentPolicy` for the duration of the call.
        let applied = unsafe { set(hwnd, &mut data) } != 0;
        if !applied {
            log::warn!("backdrop: the accent policy {state} was rejected");
        }
        applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_platform_without_a_backdrop_is_unsupported() {
        assert!(!support_for(Backdrop::Solid));
        for backend in [
            Backdrop::SystemBackdrop,
            Backdrop::LegacyAccent,
            Backdrop::Vibrancy,
        ] {
            assert!(
                support_for(backend),
                "{backend:?} has a compositor material, WARP or not"
            );
        }
    }
}
