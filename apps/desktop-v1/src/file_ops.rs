//! Pure model for the 1.0 FILES operations: the file clipboard, the undo
//! stack and the name/path validation every prompt shares.
//!
//! The panel and the shell only move these values around; the filesystem work
//! stays in `crate::backend`, which dispatches to `cob-fs` locally and SFTP
//! remotely. Keeping the decisions here makes them testable without a window.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::{IntoElement, Render, SharedString, Window, div, px};

/// Files copied or cut in the FILES panel.
///
/// The clipboard belongs to one backend: a local path copied in a local
/// workspace must never be pasted into an SFTP workspace, where the same
/// string would address a server file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileClipboard {
    /// The workspace the paths were copied from. A relative path from another
    /// workspace would address a different file, so Paste is refused there.
    pub ws: String,
    pub paths: Vec<String>,
    pub cut: bool,
    pub remote: bool,
}

/// The inverse of one completed mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileUndoKind {
    /// A move from `from` to `to`; undo moves it back.
    Rename { from: String, to: String },
    /// A copy created at `to`; undo removes it.
    Copied { to: String },
    /// A new empty file or directory; undo removes it.
    Created { path: String },
    /// A local delete into the system trash; undo restores it.
    Trashed { path: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileUndo {
    pub kind: FileUndoKind,
    pub label: String,
}

/// The drag payload for a FILES row. Deliberately a different type from
/// `PaneDrag`, so a pane drag can never move files and vice versa.
#[derive(Clone)]
pub(crate) struct FileDrag {
    /// The workspace the row belongs to; a drop into another workspace must be
    /// refused because the relative path would address a different file.
    pub ws: String,
    pub path: String,
    pub label: SharedString,
    pub is_dir: bool,
    pub remote: bool,
}

/// The preview shown while a FILES row is dragged.
pub(crate) struct FileDragGhost {
    pub label: SharedString,
}

impl Render for FileDragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().tab_bar)
            .text_xs()
            .child(self.label.clone())
    }
}

/// Parent of a workspace-relative path. The root's parent is the empty string.
pub(crate) fn parent_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((parent, _)) => parent,
        None => "",
    }
}

pub(crate) fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether `path` is `ancestor` itself or one of its descendants. An empty
/// ancestor (the workspace root) contains every path.
pub(crate) fn is_within(path: &str, ancestor: &str) -> bool {
    if ancestor.is_empty() {
        return true;
    }
    if path == ancestor {
        return true;
    }
    path.strip_prefix(ancestor)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Validate one entry name typed into a prompt.
///
/// Local names use `cob-fs`'s platform rules (reserved Windows names, trailing
/// dots). A remote server is POSIX, so `a:b` or `notes.` is legal there and
/// must not be refused on a Windows client.
pub(crate) fn validate_component(name: &str, remote: bool) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("名称不能为空".into());
    }
    if name == "." || name == ".." {
        return Err("名称不能是 . 或 ..".into());
    }
    if name.chars().any(char::is_control) {
        return Err("名称包含控制字符".into());
    }
    if remote {
        if name.contains('/') {
            return Err("名称不能包含 /".into());
        }
        Ok(())
    } else {
        if name.contains('/') || name.contains('\\') {
            return Err("名称不能包含路径分隔符".into());
        }
        cob_fs::validate_name(name).map_err(|_| "名称不符合文件系统规则".to_string())
    }
}

/// Validate a workspace-relative destination path typed into a prompt and
/// return its normalised form.
pub(crate) fn validate_rel_path(raw: &str, remote: bool) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("路径不能为空".into());
    }
    let text = if remote {
        raw.to_string()
    } else {
        raw.replace('\\', "/")
    };
    if text.starts_with('/') {
        return Err("请输入工作区内的相对路径".into());
    }
    let mut parts = Vec::new();
    for part in text.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("路径不能包含 ..".into());
        }
        validate_component(part, remote)?;
        parts.push(part);
    }
    if parts.is_empty() {
        return Err("路径不能为空".into());
    }
    Ok(parts.join("/"))
}

pub(crate) fn join_rel(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else {
        format!("{base}/{name}")
    }
}

/// A free copy name inside `dir`: `notes.txt` becomes `notes copy.txt`,
/// `notes copy 2.txt`, ... The caller checks each candidate with `stat`
/// before choosing one.
pub(crate) fn copy_name(name: &str, attempt: usize) -> String {
    let suffix = if attempt == 0 {
        " copy".to_string()
    } else {
        format!(" copy {}", attempt + 1)
    };
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}{suffix}.{extension}"),
        _ => format!("{name}{suffix}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containment_uses_path_components() {
        assert!(is_within("src/main.rs", "src"));
        assert!(is_within("src", "src"));
        assert!(!is_within("src-old/main.rs", "src"));
        assert!(!is_within("README.md", "src"));
        assert!(is_within("anything", ""));
    }

    #[test]
    fn parents_and_names_follow_the_relative_path() {
        assert_eq!(parent_of("src/main.rs"), "src");
        assert_eq!(parent_of("README.md"), "");
        assert_eq!(base_name("src/main.rs"), "main.rs");
        assert_eq!(join_rel("", "a.txt"), "a.txt");
        assert_eq!(join_rel("src", "a.txt"), "src/a.txt");
    }

    #[test]
    fn remote_names_allow_posix_characters_local_names_do_not() {
        assert!(validate_component("a:b", true).is_ok());
        assert!(validate_component("notes.", true).is_ok());
        #[cfg(windows)]
        {
            assert!(validate_component("a:b", false).is_err());
            assert!(validate_component("notes.", false).is_err());
        }
        assert!(validate_component("", false).is_err());
        assert!(validate_component("..", false).is_err());
        assert!(validate_component("a/b", false).is_err());
        assert!(validate_component("a/b", true).is_err());
    }

    #[test]
    fn relative_destinations_reject_escapes_and_keep_components() {
        assert_eq!(
            validate_rel_path("src/new file.txt", false).unwrap(),
            "src/new file.txt"
        );
        assert_eq!(validate_rel_path("./src//x", false).unwrap(), "src/x");
        assert_eq!(validate_rel_path("src\\x.txt", false).unwrap(), "src/x.txt");
        assert!(validate_rel_path("../x", false).is_err());
        assert!(validate_rel_path("/etc/passwd", true).is_err());
        assert!(validate_rel_path("a/../b", false).is_err());
        assert!(validate_rel_path("   ", false).is_err());
    }

    #[test]
    fn copy_names_keep_the_extension() {
        assert_eq!(copy_name("notes.txt", 0), "notes copy.txt");
        assert_eq!(copy_name("notes.txt", 1), "notes copy 2.txt");
        assert_eq!(copy_name(".env", 0), ".env copy");
        assert_eq!(copy_name("archive.tar.gz", 0), "archive.tar copy.gz");
    }
}
