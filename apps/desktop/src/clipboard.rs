//! System clipboard integration for file selections.
//!
//! GPUI's clipboard carries text only, while Explorer and other applications
//! expect a `CF_HDROP` payload for files. The FILES copy actions call this
//! module so one Ctrl+C fills both the in-app clipboard and the OS one. Remote
//! panes keep the in-app clipboard: their paths do not exist locally.

use std::path::PathBuf;

/// Put absolute local paths on the system clipboard. Returns whether the
/// platform accepted them; unsupported platforms always return false.
#[cfg(windows)]
pub fn copy_files(paths: &[PathBuf]) -> bool {
    imp::put_files(paths, false)
}

/// Like [`copy_files`], but also advertises `DROPEFFECT_MOVE` through the
/// private "Preferred DropEffect" format, so Explorer and other drop targets
/// move the files instead of copying them.
#[cfg(windows)]
pub fn cut_files(paths: &[PathBuf]) -> bool {
    imp::put_files(paths, true)
}

#[cfg(not(windows))]
pub fn copy_files(_paths: &[PathBuf]) -> bool {
    false
}

#[cfg(not(windows))]
pub fn cut_files(_paths: &[PathBuf]) -> bool {
    false
}

#[cfg(windows)]
mod imp {
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::{CF_HDROP, DROPEFFECT_MOVE};
    use windows_sys::Win32::UI::Shell::DROPFILES;

    /// Explorer reads this private clipboard format to decide whether a
    /// `CF_HDROP` paste is a copy or a move.
    const PREFERRED_DROP_EFFECT: &str = "Preferred DropEffect";

    pub fn put_files(paths: &[PathBuf], cut: bool) -> bool {
        let paths: Vec<PathBuf> = paths
            .iter()
            .filter(|path| path.is_absolute())
            .cloned()
            .collect();
        if paths.is_empty() {
            return false;
        }
        let block = drop_files_block(&paths);
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, block.len());
            if memory.is_null() {
                return false;
            }
            let target = GlobalLock(memory).cast::<u8>();
            if target.is_null() {
                GlobalFree(memory);
                return false;
            }
            std::ptr::copy_nonoverlapping(block.as_ptr(), target, block.len());
            GlobalUnlock(memory);

            if !open_with_retry() {
                GlobalFree(memory);
                return false;
            }
            EmptyClipboard();
            // On success the clipboard owns the block; do not free it.
            let stored = SetClipboardData(u32::from(CF_HDROP), memory);
            let moved = !cut || set_preferred_drop_effect(DROPEFFECT_MOVE);
            CloseClipboard();
            if stored.is_null() {
                GlobalFree(memory);
                return false;
            }
            if cut && !moved {
                // The files are still on the clipboard as a copy; dropping
                // them somewhere copies instead of moves, which is safe.
                log::debug!("clipboard did not accept the preferred drop effect");
            }
            true
        }
    }

    /// Write the `DWORD` preferred drop effect (copy/move/link) next to the
    /// `CF_HDROP` payload. Must be called while the clipboard is open.
    unsafe fn set_preferred_drop_effect(effect: u32) -> bool {
        let name: Vec<u16> = PREFERRED_DROP_EFFECT
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
        if format == 0 {
            return false;
        }
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of::<u32>()) };
        if memory.is_null() {
            return false;
        }
        let target = unsafe { GlobalLock(memory).cast::<u32>() };
        if target.is_null() {
            unsafe { GlobalFree(memory) };
            return false;
        }
        unsafe { *target = effect };
        unsafe { GlobalUnlock(memory) };
        let stored = unsafe { SetClipboardData(format, memory) };
        if stored.is_null() {
            unsafe { GlobalFree(memory) };
            return false;
        }
        true
    }

    /// Another process can hold the clipboard for a few milliseconds; retry
    /// instead of failing the user's copy.
    fn open_with_retry() -> bool {
        for _ in 0..4 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        false
    }

    /// `DROPFILES` header followed by a wide, double-NUL-terminated list.
    fn drop_files_block(paths: &[PathBuf]) -> Vec<u8> {
        let mut wide = Vec::new();
        for path in paths {
            // `to_string_lossy` turns an unpaired surrogate in a Windows file
            // name into U+FFFD, so the pasted path no longer exists. Encode
            // the OS string's wide units verbatim instead.
            wide.extend(path.as_os_str().encode_wide());
            wide.push(0);
        }
        wide.push(0);

        let header = size_of::<DROPFILES>();
        let mut block = vec![0u8; header + wide.len() * size_of::<u16>()];
        let mut value: DROPFILES = unsafe { zeroed() };
        value.pFiles = header as u32;
        value.fWide = 1;
        unsafe {
            std::ptr::write_unaligned(block.as_mut_ptr().cast::<DROPFILES>(), value);
        }
        for (index, unit) in wide.iter().enumerate() {
            let offset = header + index * size_of::<u16>();
            block[offset..offset + 2].copy_from_slice(&unit.to_ne_bytes());
        }
        block
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn units(block: &[u8]) -> Vec<u16> {
            block[size_of::<DROPFILES>()..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_ne_bytes(*pair))
                .collect()
        }

        #[test]
        fn a_non_unicode_name_keeps_its_original_wide_units() {
            use std::ffi::OsString;
            use std::os::windows::ffi::OsStringExt;

            // A, a lone surrogate (legal in NTFS names, not in Rust strings),
            // and B. `to_string_lossy` would replace the surrogate with U+FFFD.
            let name = OsString::from_wide(&[0x0041, 0xD800, 0x0042]);
            let block = drop_files_block(&[PathBuf::from(name)]);
            let units = units(&block);
            assert!(
                units.windows(3).any(|run| run == [0x0041, 0xD800, 0x0042]),
                "the original wide units were not preserved"
            );
            assert!(!units.contains(&0xFFFD));
        }

        #[test]
        fn block_is_a_wide_double_null_list() {
            let block = drop_files_block(&[PathBuf::from(r"C:\a b\c.txt")]);
            let header = unsafe { std::ptr::read_unaligned(block.as_ptr().cast::<DROPFILES>()) };
            // `DROPFILES` is packed; load fields by value before comparing.
            let p_files = header.pFiles;
            let f_wide = header.fWide;
            assert_eq!(p_files as usize, size_of::<DROPFILES>());
            assert_eq!(f_wide, 1);
            let units = units(&block);
            assert_eq!(units[units.len() - 1], 0);
            assert_eq!(units[units.len() - 2], 0);
            let text = String::from_utf16_lossy(&units[..units.len() - 2]);
            assert_eq!(text, r"C:\a b\c.txt");
        }

        #[test]
        fn block_lists_every_path_in_order() {
            let block = drop_files_block(&[PathBuf::from(r"C:\one"), PathBuf::from(r"D:\two")]);
            let units = units(&block);
            let text = String::from_utf16_lossy(&units[..units.len() - 2]);
            assert_eq!(text, "C:\\one\u{0}D:\\two");
        }

        /// Replaces the real clipboard; run deliberately:
        /// `cargo test -p cobdeck system_clipboard -- --ignored`.
        #[test]
        #[ignore = "replaces the system clipboard"]
        fn system_clipboard_cut_advertises_move() {
            use windows_sys::Win32::System::DataExchange::GetClipboardData;

            let path = std::env::temp_dir().join(format!("cobdeck-cut-{}.txt", std::process::id()));
            std::fs::write(&path, b"probe").expect("temp file");
            assert!(crate::clipboard::cut_files(std::slice::from_ref(&path)));

            unsafe {
                assert!(OpenClipboard(std::ptr::null_mut()) != 0);
                let name: Vec<u16> = PREFERRED_DROP_EFFECT
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let format = RegisterClipboardFormatW(name.as_ptr());
                assert_ne!(format, 0);
                let handle = GetClipboardData(format);
                assert!(!handle.is_null(), "no preferred drop effect");
                let pointer = GlobalLock(handle).cast::<u32>();
                assert!(!pointer.is_null());
                let effect = *pointer;
                GlobalUnlock(handle);
                CloseClipboard();
                assert_eq!(effect, DROPEFFECT_MOVE);
            }
            let _ = std::fs::remove_file(&path);
        }

        /// Replaces the real clipboard; run deliberately:
        /// `cargo test -p cobdeck system_clipboard -- --ignored`.
        #[test]
        #[ignore = "replaces the system clipboard"]
        fn system_clipboard_round_trip() {
            use windows_sys::Win32::System::DataExchange::GetClipboardData;
            use windows_sys::Win32::UI::Shell::DragQueryFileW;

            let path =
                std::env::temp_dir().join(format!("cobdeck-clipboard-{}.txt", std::process::id()));
            std::fs::write(&path, b"probe").expect("temp file");
            assert!(crate::clipboard::copy_files(std::slice::from_ref(&path)));

            unsafe {
                assert!(OpenClipboard(std::ptr::null_mut()) != 0);
                let handle = GetClipboardData(u32::from(CF_HDROP));
                assert!(!handle.is_null(), "clipboard has no CF_HDROP payload");
                assert_eq!(DragQueryFileW(handle, u32::MAX, std::ptr::null_mut(), 0), 1);
                let mut buffer = vec![0u16; 260];
                let len = DragQueryFileW(handle, 0, buffer.as_mut_ptr(), buffer.len() as u32);
                CloseClipboard();
                let text = String::from_utf16_lossy(&buffer[..len as usize]);
                assert_eq!(std::path::Path::new(&text), path.as_path());
            }
            let _ = std::fs::remove_file(&path);
        }
    }
}
