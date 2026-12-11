//! Small platform integration helpers that are not GPUI or kernel concerns.

use std::path::Path;

/// Open a directory in the system file manager.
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

/// Launch a downloaded installer with its registered shell handler.
#[cfg(target_os = "windows")]
pub fn launch_file(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Ole::{OleInitialize, OleUninitialize};
    use windows_sys::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let open: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    unsafe {
        if OleInitialize(std::ptr::null()) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.lpVerb = open.as_ptr();
        info.lpFile = wide.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        let launched = ShellExecuteExW(&mut info);
        let error = std::io::Error::last_os_error();
        OleUninitialize();
        if launched != 0 { Ok(()) } else { Err(error) }
    }
}

#[cfg(target_os = "macos")]
pub fn open_directory(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    Command::new("open").arg(path).spawn().map(|_| ())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn open_directory(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    Command::new("xdg-open").arg(path).spawn().map(|_| ())
}

#[cfg(target_os = "macos")]
pub fn launch_file(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    Command::new("open").arg(path).spawn().map(|_| ())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn launch_file(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    Command::new("xdg-open").arg(path).spawn().map(|_| ())
}
