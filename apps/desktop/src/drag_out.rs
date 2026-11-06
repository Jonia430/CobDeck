//! Dragging remote files out of the window (S7 download).
//!
//! OLE cannot stream SFTP content: a drop target (Explorer, the desktop, a
//! mail client) copies from local file paths named by `CF_HDROP`. Remote
//! entries are therefore staged into a per-drag directory under the temp
//! directory first, and that local copy is handed to the OS. The staging
//! directory is deleted after the shell has had time to finish the copy, and
//! stale ones are pruned at startup.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use cob_brand::SLUG;

/// How long a staging directory is kept after a successful drop. Explorer may
/// still be copying bytes after the drag loop returns (large files copy with a
/// progress dialog), so it must not be deleted immediately.
pub(crate) const KEEP_AFTER_DROP: Duration = Duration::from_secs(30 * 60);

/// Staging directories older than this are removed at startup.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

static SERIAL: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DragOutcome {
    /// The target accepted the drop and copied the files.
    Dropped,
    /// The user cancelled, released outside any target, or dropped with an
    /// effect other than copy.
    Cancelled,
    /// The native drag could not start; the message is user-visible.
    Failed(String),
}

/// Directory that holds this app's drag staging directories.
pub(crate) fn dir() -> PathBuf {
    std::env::temp_dir().join(format!("{}-drag", SLUG))
}

/// A fresh directory for one drag operation.
pub(crate) fn new_staging_dir() -> PathBuf {
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    dir().join(format!("{}-{serial}", std::process::id()))
}

/// Delete staging directories older than `max_age`, returning how many were
/// removed. Unreadable entries are ignored: cleanup must never block startup.
pub(crate) fn prune(root: &Path, max_age: Duration) -> usize {
    prune_at(root, max_age, SystemTime::now())
}

fn prune_at(root: &Path, max_age: Duration, now: SystemTime) -> usize {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if now.duration_since(modified).unwrap_or_default() >= max_age
            && fs::remove_dir_all(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Remove one staging directory. A copy still in progress keeps a handle; the
/// failure is ignored and the next startup prune removes it.
pub(crate) fn discard(staging: &Path) {
    let _ = fs::remove_dir_all(staging);
}

/// Whether this platform can hand files to the OS drag loop. Drag-out is a
/// Windows OLE feature; the staging download must not start elsewhere.
pub(crate) const fn supported() -> bool {
    cfg!(windows)
}

/// Whether the primary mouse button is still held. Staging is cancelled when
/// the user releases outside the window before the files are ready.
#[cfg(windows)]
pub(crate) fn left_button_down() -> bool {
    imp::key_down(imp::KEY_LBUTTON)
}

/// Whether Escape is held, so a long staging download can be abandoned the
/// same way the native drag loop abandons a drag.
#[cfg(windows)]
pub(crate) fn escape_down() -> bool {
    imp::key_down(imp::KEY_ESCAPE)
}

#[cfg(not(windows))]
pub(crate) fn left_button_down() -> bool {
    true
}

#[cfg(not(windows))]
pub(crate) fn escape_down() -> bool {
    false
}

/// Hand local files to the OS drag loop. Blocks until the drop completes and
/// must be called on the UI thread with OLE initialized (both are true inside
/// a GPUI foreground task).
#[cfg(windows)]
pub(crate) fn drag_files(paths: &[PathBuf]) -> DragOutcome {
    imp::drag_files(paths)
}

#[cfg(not(windows))]
pub(crate) fn drag_files(_paths: &[PathBuf]) -> DragOutcome {
    DragOutcome::Failed("dragging files out of the window is only supported on Windows".to_string())
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    use windows::Win32::Foundation::{
        DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    };
    use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IDataObject};
    use windows::Win32::System::Ole::{
        DROPEFFECT, DROPEFFECT_COPY, DoDragDrop, IDropSource, IDropSource_Impl,
    };
    use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, VK_ESCAPE, VK_LBUTTON,
    };
    use windows::Win32::UI::Shell::{
        Common::ITEMIDLIST, IShellFolder, SHGetDesktopFolder, SHParseDisplayName,
    };
    use windows::core::{BOOL, HSTRING, implement};

    use super::DragOutcome;

    pub(super) const KEY_LBUTTON: i32 = VK_LBUTTON.0 as i32;
    pub(super) const KEY_ESCAPE: i32 = VK_ESCAPE.0 as i32;

    pub(super) fn key_down(key: i32) -> bool {
        unsafe { (GetAsyncKeyState(key) as u16 & 0x8000) != 0 }
    }

    #[implement(IDropSource)]
    struct FileDropSource;

    impl IDropSource_Impl for FileDropSource_Impl {
        fn QueryContinueDrag(
            &self,
            escape_pressed: BOOL,
            key_state: MODIFIERKEYS_FLAGS,
        ) -> windows::core::HRESULT {
            if escape_pressed.as_bool() {
                DRAGDROP_S_CANCEL
            } else if !key_state.contains(MK_LBUTTON) {
                DRAGDROP_S_DROP
            } else {
                DRAGDROP_S_USEDEFAULTCURSORS
            }
        }

        fn GiveFeedback(&self, _effect: DROPEFFECT) -> windows::core::HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    /// A shell data object plus the item identifiers it renders from.
    ///
    /// The data object does not copy the pidls: it asks the desktop folder to
    /// resolve them when a target requests `CF_HDROP`, so both the folder and
    /// the pidls must outlive the drag. Dropping this value releases them.
    pub(super) struct FileDataObject {
        pub(super) data: IDataObject,
        _folder: IShellFolder,
        pidls: Vec<*mut ITEMIDLIST>,
    }

    impl Drop for FileDataObject {
        fn drop(&mut self) {
            for pidl in self.pidls.drain(..) {
                unsafe { CoTaskMemFree(Some(pidl as *const core::ffi::c_void)) };
            }
        }
    }

    /// Build the shell's own data object for absolute paths. It already
    /// implements `EnumFormatEtc` and delayed rendering, so this module only
    /// provides the drop source.
    pub(super) unsafe fn file_data_object(
        paths: &[PathBuf],
    ) -> windows::core::Result<FileDataObject> {
        let folder = unsafe { SHGetDesktopFolder() }?;
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        for path in paths {
            let name = HSTRING::from(path.as_path());
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            let parsed =
                unsafe { SHParseDisplayName(&name, None::<&IBindCtx>, &mut pidl, 0, None) };
            if let Err(error) = parsed {
                for pidl in pidls {
                    unsafe { CoTaskMemFree(Some(pidl as *const core::ffi::c_void)) };
                }
                return Err(error);
            }
            pidls.push(pidl);
        }
        let children: Vec<*const ITEMIDLIST> = pidls
            .iter()
            .map(|pidl| *pidl as *const ITEMIDLIST)
            .collect();
        // `GetUIObjectOf` is how Explorer itself obtains the drag data object
        // for a folder's child items; `SHCreateDataObject` is the helper for
        // the same job but its desktop-folder form does not render `CF_HDROP`
        // for absolute pidls (it answers `S_FALSE` to `QueryGetData`).
        let data = unsafe {
            folder.GetUIObjectOf::<IDataObject>(
                windows::Win32::Foundation::HWND::default(),
                &children,
                None,
            )
        };
        match data {
            Ok(data) => Ok(FileDataObject {
                data,
                _folder: folder,
                pidls,
            }),
            Err(error) => {
                for pidl in pidls {
                    unsafe { CoTaskMemFree(Some(pidl as *const core::ffi::c_void)) };
                }
                Err(error)
            }
        }
    }

    pub(super) fn drag_files(paths: &[PathBuf]) -> DragOutcome {
        let paths: Vec<PathBuf> = paths
            .iter()
            .filter(|path| path.is_absolute())
            .cloned()
            .collect();
        if paths.is_empty() {
            return DragOutcome::Failed("no files to drag".to_string());
        }
        let object = match unsafe { file_data_object(&paths) } {
            Ok(object) => object,
            Err(error) => return DragOutcome::Failed(format!("cannot start the drag: {error}")),
        };
        let source: IDropSource = FileDropSource.into();
        let mut effect = DROPEFFECT(0);
        // GPUI still holds the mouse capture taken on mouse-down. OLE's drag
        // loop installs its own capture window, so hand it back first.
        let _ = unsafe { ReleaseCapture() };
        let result = unsafe { DoDragDrop(&object.data, &source, DROPEFFECT_COPY, &mut effect) };
        if result == DRAGDROP_S_CANCEL {
            DragOutcome::Cancelled
        } else if result == DRAGDROP_S_DROP {
            if effect.0 & DROPEFFECT_COPY.0 != 0 {
                DragOutcome::Dropped
            } else {
                DragOutcome::Cancelled
            }
        } else if result.is_err() {
            DragOutcome::Failed(format!("the drag loop failed: {result:?}"))
        } else {
            DragOutcome::Cancelled
        }
    }

    /// Exercises the real shell data object without starting a drag loop.
    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{
            CF_HDROP, OleInitialize, OleUninitialize, ReleaseStgMedium,
        };
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        #[test]
        fn the_shell_data_object_exposes_cf_hdrop() {
            struct Ole(bool);
            impl Drop for Ole {
                fn drop(&mut self) {
                    if self.0 {
                        unsafe { OleUninitialize() };
                    }
                }
            }
            // A harness thread may already own an apartment
            // (`RPC_E_CHANGED_MODE`); shell data objects still work there.
            let _ole = Ole(unsafe { OleInitialize(None) }.is_ok());

            let path = std::env::temp_dir()
                .join(format!("cob-drag-out-cf-hdrop-{}.txt", std::process::id()));
            std::fs::write(&path, b"probe").unwrap();
            let object =
                unsafe { file_data_object(std::slice::from_ref(&path)) }.expect("data object");
            let data = &object.data;
            let format = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            assert!(
                unsafe { data.QueryGetData(&format) }.is_ok(),
                "the data object must accept CF_HDROP"
            );
            let medium: STGMEDIUM = match unsafe { data.GetData(&format) } {
                Ok(medium) => medium,
                Err(error) => panic!("CF_HDROP payload: {error:?} (query {:?})", unsafe {
                    data.QueryGetData(&format)
                }),
            };
            unsafe {
                let handle = HDROP(medium.u.hGlobal.0);
                assert_eq!(DragQueryFileW(handle, u32::MAX, None), 1);
                let mut buffer = vec![0u16; 512];
                let written = DragQueryFileW(handle, 0, Some(&mut buffer));
                let text = String::from_utf16_lossy(&buffer[..written as usize]);
                assert_eq!(std::path::Path::new(&text), path.as_path());
                let mut medium = medium;
                ReleaseStgMedium(&mut medium);
            }
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cob-drag-out-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch directory");
        dir
    }

    #[test]
    fn staging_directories_are_unique_per_drag() {
        let first = new_staging_dir();
        let second = new_staging_dir();
        assert_ne!(first, second);
        assert!(first.starts_with(dir()));
    }

    #[test]
    fn prune_removes_only_old_staging_directories() {
        let root = scratch("prune");
        let directory = root.join("staging");
        fs::create_dir_all(&directory).unwrap();

        let now = SystemTime::now();
        assert_eq!(prune_at(&root, MAX_AGE, now), 0);
        assert!(directory.exists());
        assert_eq!(
            prune_at(&root, MAX_AGE, now + MAX_AGE + Duration::from_secs(60)),
            1
        );
        assert!(!directory.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_root_is_not_an_error() {
        assert_eq!(prune(&PathBuf::from(r"Z:\no-such-cobdeck-dir"), MAX_AGE), 0);
    }
}
