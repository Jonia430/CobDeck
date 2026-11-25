//! Small platform integration helpers that are not GPUI or kernel concerns.

use std::path::Path;

/// Open a directory in the system file manager.
///
/// The hand-off is asynchronous: the shell call runs on its own thread and
/// never touches GPUI state, so the caller only pays for the thread spawn.
///
/// Windows must go through `ShellExecuteExW`, not `Command::new("explorer.exe")`:
/// spawning Explorer returns success but hands the request to a running shell
/// that may never open a window. The call cannot stay on the UI thread either,
/// because it may pump that thread's message queue while the shell resolves the
/// request; on GPUI's UI thread that re-enters the event loop while the app
/// state is borrowed ("RefCell already borrowed"). A dedicated thread also
/// gives the call the OLE apartment the shell expects.
#[cfg(target_os = "windows")]
pub fn open_directory(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Ole::{OleInitialize, OleUninitialize};
    use windows_sys::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("open-directory".to_string())
        .spawn(move || unsafe {
            if OleInitialize(std::ptr::null()) < 0 {
                log::warn!("open directory {}: OLE init failed", path.display());
                return;
            }
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let open: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
            // `ShellExecuteExW` (not `ShellExecuteW`) is the request the
            // Windows shell itself exposes and what `Start-Process` uses.
            // Zeroed is the documented all-defaults form.
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.lpVerb = open.as_ptr();
            info.lpFile = wide.as_ptr();
            info.nShow = SW_SHOWNORMAL;
            if ShellExecuteExW(&mut info) == 0 {
                log::warn!(
                    "open directory {}: {}",
                    path.display(),
                    std::io::Error::last_os_error()
                );
            }
            OleUninitialize();
        })
        .map(|_| ())
}

/// macOS hands the path to `open`, which is already a detached process: it may
/// stay alive long after CobDeck exits, so its status says nothing about
/// whether the window appeared.
#[cfg(target_os = "macos")]
pub fn open_directory(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    Command::new("open").arg(path).spawn().map(|_child| ())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn open_directory(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    Command::new("xdg-open").arg(path).spawn().map(|_child| ())
}

/// Windows ends an IME composition with `WM_IME_ENDCOMPOSITION`, which
/// gpui-fast does not handle and whose `unmark_text` is dead on Windows.
/// Subclass the window once and count these messages, so a text field can tell
/// that its composition is over even when the IME (Sogou's own popup, for
/// example) never sent a final composition string.
#[cfg(target_os = "windows")]
pub(crate) fn install_ime_end_hook(window: &gpui::Window) {
    ime_end::install(window);
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn install_ime_end_hook(_window: &gpui::Window) {}

/// Bumped for every composition Windows ends; a field records it when its
/// composition starts and treats a changed value as the end.
#[cfg(target_os = "windows")]
pub(crate) fn ime_composition_generation() -> u64 {
    ime_end::generation()
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn ime_composition_generation() -> u64 {
    0
}

#[cfg(target_os = "windows")]
mod ime_end {
    use std::{
        collections::HashMap,
        sync::{
            Mutex,
            atomic::{AtomicU64, Ordering},
        },
    };

    use gpui::Window;
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, SetWindowLongPtrW, WM_IME_ENDCOMPOSITION,
        WM_NCDESTROY, WNDPROC,
    };

    static GENERATION: AtomicU64 = AtomicU64::new(0);
    /// gpui's window procedure for each window we subclassed, keyed by `HWND`
    /// so every window keeps its own chain.
    static GPUI: Mutex<Option<HashMap<isize, WNDPROC>>> = Mutex::new(None);

    pub(super) fn generation() -> u64 {
        GENERATION.load(Ordering::Relaxed)
    }

    pub(super) fn install(window: &Window) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let mut gpui = GPUI.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let procedures = gpui.get_or_insert_with(HashMap::new);
        if procedures.contains_key(&(hwnd as isize)) {
            return;
        }
        // SAFETY: the window belongs to this process; the return value is the
        // procedure that was installed, which `ended` calls back into.
        let previous =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ended as *const () as isize) };
        if previous == 0 {
            log::error!("platform: the window's IME procedure does not read");
            return;
        }
        // SAFETY: `SetWindowLongPtrW` returns the previous `GWLP_WNDPROC`
        // value, which is a window procedure by contract.
        procedures.insert(hwnd as isize, unsafe {
            std::mem::transmute::<isize, WNDPROC>(previous)
        });
    }

    /// The window's procedure: count the IME's end messages; everything else
    /// is gpui's.
    ///
    /// SAFETY: called by the window manager with the window's own `HWND`.
    unsafe extern "system" fn ended(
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
        match message {
            WM_IME_ENDCOMPOSITION => {
                GENERATION.fetch_add(1, Ordering::Relaxed);
            }
            WM_NCDESTROY => {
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
}
