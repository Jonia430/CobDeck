//! Small platform integration helpers that are not GPUI or kernel concerns.

use std::path::Path;

/// Open a directory in the system file manager.
///
/// On Windows this must go through `ShellExecuteExW`, not
/// `Command::new("explorer.exe")`: spawning Explorer directly returns success
/// but hands the request to an existing shell that may never open a window.
/// On the other platforms the child is detached, because a file manager may
/// stay open long after CobDeck exits and its exit status says nothing about
/// whether the window appeared.
#[cfg(target_os = "windows")]
pub fn open_directory(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let open: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    // `ShellExecuteW` returns SE_ERR_ACCESSDENIED (5) when it is called from a
    // thread without the shell's COM apartment; `ShellExecuteExW` is the same
    // request through the API the Windows shell itself exposes, and is what
    // `Start-Process` uses. Zeroed is the documented all-defaults form.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.lpVerb = open.as_ptr();
    info.lpFile = wide.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    if unsafe { ShellExecuteExW(&mut info) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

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
