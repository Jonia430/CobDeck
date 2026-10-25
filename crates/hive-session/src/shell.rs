//! Resolve a sensible interactive shell for the current platform.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct ShellSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub label: String,
}

pub fn resolve(program: Option<&str>, args: &[String], label: &str) -> ShellSpec {
    if let Some(program) = program {
        let path = PathBuf::from(program);
        let label = if label.trim().is_empty() {
            path.file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("shell")
                .to_string()
        } else {
            label.to_string()
        };
        return ShellSpec {
            program: path,
            args: args.to_vec(),
            label,
        };
    }

    #[cfg(windows)]
    {
        for candidate in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
            if let Some(path) = find_on_path(candidate) {
                let args = if candidate == "cmd.exe" {
                    Vec::new()
                } else {
                    vec!["-NoLogo".to_string()]
                };
                return ShellSpec {
                    program: path,
                    args,
                    label: shell_label(candidate),
                };
            }
        }
        let comspec = std::env::var_os("COMSPEC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("cmd.exe"));
        return ShellSpec {
            label: shell_label("cmd.exe"),
            program: comspec,
            args: Vec::new(),
        };
    }

    #[cfg(not(windows))]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(shell) = std::env::var_os("SHELL") {
            candidates.push(PathBuf::from(shell));
        }
        candidates.push(PathBuf::from("/bin/zsh"));
        candidates.push(PathBuf::from("/bin/bash"));
        candidates.push(PathBuf::from("/bin/sh"));
        for path in candidates {
            if path.is_file() {
                let label = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .map(shell_label)
                    .unwrap_or_else(|| "shell".to_string());
                return ShellSpec {
                    program: path,
                    args: Vec::new(),
                    label,
                };
            }
        }
        ShellSpec {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
            label: "sh".to_string(),
        }
    }
}

fn shell_label(program: &str) -> String {
    match program.to_ascii_lowercase().as_str() {
        "pwsh.exe" | "pwsh" => "PowerShell 7".to_string(),
        "powershell.exe" | "powershell" => "Windows PowerShell".to_string(),
        "cmd.exe" | "cmd" => "Command Prompt".to_string(),
        "zsh" => "zsh".to_string(),
        "bash" => "bash".to_string(),
        other => other.trim_end_matches(".exe").to_string(),
    }
}

fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    path.is_file()
}
