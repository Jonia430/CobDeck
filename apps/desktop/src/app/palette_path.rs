use std::path::{Path, PathBuf};

/// Strip quotes that Explorer and shells add when they copy a path.
fn palette_path_text(query: &str) -> Option<&str> {
    let text = query.trim();
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'"' | b'\'') && bytes[bytes.len() - 1] == bytes[0] {
        let inner = &text[1..text.len() - 1];
        return (!inner.trim().is_empty()).then_some(inner);
    }
    Some(text)
}

/// Classify a native path without touching the filesystem during render.
/// Existence and file type are checked by the same server probe as on SSH.
pub(super) fn palette_local_path(query: &str, root: &Path) -> Option<PalettePath> {
    use std::path::Component;
    let requested = root.join(palette_path_text(query)?);
    if !requested.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in requested.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    if normalized == root || normalized.file_name().is_none() {
        return None;
    }
    let absolute = normalized.to_str()?.to_owned();
    Some(match normalized.strip_prefix(root) {
        Ok(relative) => PalettePath::Workspace {
            relative: relative.to_str()?.replace('\\', "/"),
            absolute,
        },
        Err(_) => PalettePath::External { absolute },
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PalettePath {
    Workspace { relative: String, absolute: String },
    External { absolute: String },
}

/// Canonicalize a POSIX absolute path lexically. Remote paths are POSIX, so a
/// backslash is a legal file-name byte rather than a separator.
fn normalize_posix_absolute(path: &str) -> Option<String> {
    if !path.starts_with('/') || path.contains('\0') || path.chars().any(char::is_control) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn posix_relative_to(root: &str, path: &str) -> Option<String> {
    if root == "/" {
        let rest = path.strip_prefix('/')?;
        return (!rest.is_empty()).then(|| rest.to_string());
    }
    let rest = path.strip_prefix(root)?.strip_prefix('/')?;
    (!rest.is_empty()).then(|| rest.to_string())
}

/// Interpret a command-palette query as a remote file path. Relative paths
/// and `~/` are resolved against the active workspace root and the remote
/// login directory; absolute paths outside the workspace stay absolute.
pub(super) fn palette_remote_path(
    query: &str,
    workspace_root: &str,
    home: &str,
) -> Option<PalettePath> {
    let text = palette_path_text(query)?;
    if text.contains('\0') || text.chars().any(char::is_control) {
        return None;
    }
    let expanded = if text == "~" || text.starts_with("~/") {
        crate::remote::expand_remote_tilde(text, home)
    } else {
        text.to_string()
    };
    if expanded.contains('\0') || expanded.chars().any(char::is_control) {
        return None;
    }
    let root = normalize_posix_absolute(workspace_root.trim())?;
    let raw = if expanded.starts_with('/') {
        expanded
    } else if expanded.starts_with('~') {
        // `~user` is left to the server, as in a remote shell.
        return None;
    } else if root == "/" {
        format!("/{expanded}")
    } else {
        format!("{root}/{expanded}")
    };
    let absolute = normalize_posix_absolute(&raw)?;
    if absolute == root || absolute == "/" {
        return None;
    }
    match posix_relative_to(&root, &absolute) {
        Some(relative) => Some(PalettePath::Workspace { relative, absolute }),
        None => Some(PalettePath::External { absolute }),
    }
}

#[cfg(test)]
mod command_palette_path_tests {
    use super::{
        PalettePath, normalize_posix_absolute, palette_local_path, palette_path_text,
        palette_remote_path,
    };

    #[test]
    fn copied_quoted_paths_are_accepted() {
        assert_eq!(
            palette_path_text("  C:\\notes.txt  "),
            Some("C:\\notes.txt")
        );
        assert_eq!(
            palette_path_text("\"C:\\notes with spaces.txt\""),
            Some("C:\\notes with spaces.txt")
        );
        assert_eq!(
            palette_path_text("'C:\\notes with spaces.txt'"),
            Some("C:\\notes with spaces.txt")
        );
        assert_eq!(palette_path_text("   "), None);
    }

    #[test]
    fn native_paths_are_classified_before_the_server_probe() {
        let root = std::env::temp_dir().join("workspace");
        let file = root.join("inside.txt");
        let expected = Some(PalettePath::Workspace {
            absolute: file.display().to_string(),
            relative: "inside.txt".into(),
        });
        assert_eq!(palette_local_path("./dir/../inside.txt", &root), expected);
        assert_eq!(
            palette_local_path(&format!("\"{}\"", file.display()), &root),
            expected
        );
        assert_eq!(
            palette_local_path("../outside.txt", &root),
            Some(PalettePath::External {
                absolute: root
                    .parent()
                    .unwrap()
                    .join("outside.txt")
                    .display()
                    .to_string(),
            })
        );
        assert_eq!(palette_local_path(".", &root), None);
    }

    #[test]
    fn posix_paths_normalize_lexically() {
        assert_eq!(
            normalize_posix_absolute("/srv//app/./src/../main.rs"),
            Some("/srv/app/main.rs".to_string())
        );
        assert_eq!(normalize_posix_absolute("/.."), Some("/".to_string()));
        assert_eq!(normalize_posix_absolute("relative/path"), None);
        assert_eq!(normalize_posix_absolute("/srv/app\n"), None);
    }

    #[test]
    fn remote_palette_paths_resolve_inside_and_outside_the_workspace() {
        assert_eq!(
            palette_remote_path("src/main.rs", "/srv/app", "/home/dev"),
            Some(PalettePath::Workspace {
                relative: "src/main.rs".to_string(),
                absolute: "/srv/app/src/main.rs".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("\"/srv/app/README.md\"", "/srv/app/", "/home/dev"),
            Some(PalettePath::Workspace {
                relative: "README.md".to_string(),
                absolute: "/srv/app/README.md".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("~/app/src/lib.rs", "/home/dev", "/home/dev"),
            Some(PalettePath::Workspace {
                relative: "app/src/lib.rs".to_string(),
                absolute: "/home/dev/app/src/lib.rs".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("/srv/app/./a/../b.txt", "/srv/app", "/home/dev"),
            Some(PalettePath::Workspace {
                relative: "b.txt".to_string(),
                absolute: "/srv/app/b.txt".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("/etc/hosts", "/srv/app", "/home/dev"),
            Some(PalettePath::External {
                absolute: "/etc/hosts".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("../other/log.txt", "/srv/app", "/home/dev"),
            Some(PalettePath::External {
                absolute: "/srv/other/log.txt".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("rootfile.txt", "/", "/home/dev"),
            Some(PalettePath::Workspace {
                relative: "rootfile.txt".to_string(),
                absolute: "/rootfile.txt".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("/srv/app", "/srv/app", "/home/dev"),
            None
        );
        assert_eq!(
            palette_remote_path("~other/x", "/srv/app", "/home/dev"),
            None
        );
        assert_eq!(palette_remote_path("   ", "/srv/app", "/home/dev"), None);
    }
}
