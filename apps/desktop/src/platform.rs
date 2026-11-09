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
