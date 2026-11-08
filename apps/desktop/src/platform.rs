//! Small platform integration helpers that are not GPUI or kernel concerns.

use std::path::Path;
use std::process::Command;

/// Open a directory in the system file manager. The child is detached: a file
/// manager may stay open long after CobDeck exits, and its exit status says
/// nothing about whether the window appeared.
pub fn open_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    let mut command = {
        // `explorer.exe` opens the folder; it occasionally exits 1 even when
        // the window opened, so only a failed spawn is treated as an error.
        let mut command = Command::new("explorer.exe");
        command.arg(path);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg(path);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = Command::new("xdg-open");
        command.arg(path);
        command
    };
    command.spawn().map(|_child| ())
}
