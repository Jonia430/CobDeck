//! Resolve a sensible interactive shell for the current platform.

use std::fs;
use std::path::{Path, PathBuf};

/// The colored prompt passed inline to PowerShell. ANSI 8-15 come from the
/// active terminal palette, so the prompt follows every terminal theme. The
/// one-liner avoids dot-sourcing a file, which some language modes refuse.
const POWERSHELL_PROMPT: &str = r##"
function global:prompt {
    $ok = $?
    $e = [char]27
    $user = if ($env:USERNAME) { $env:USERNAME } elseif ($env:USER) { $env:USER } else { 'user' }
    $where = $PWD.Path
    if ($HOME -and $where -like "$HOME*") {
        $where = '~' + $where.Substring($HOME.Length)
    }
    $branch = ''
    try {
        $name = git -C $PWD --no-optional-locks rev-parse --abbrev-ref HEAD 2>$null | Select-Object -First 1
        $code = Get-Variable LASTEXITCODE -ValueOnly -ErrorAction Ignore
        if ($null -ne $code -and $code -eq 0 -and $name) {
            $branch = " $e[92m($($name.Trim()))$e[0m"
        }
    } catch {}
    $mark = if ($ok) { "$e[95m" } else { "$e[91m" }
    "$e[96m$user$e[0m $e[94m$where$e[0m$branch`n$mark❯$e[0m "
}
"##;

/// The colored prompt written for Bash. It sources the user's rc file first.
const BASH_PROMPT: &str = r##"
# HiveDeck: source the user's own settings before replacing the prompt.
[ -f "$HOME/.bashrc" ] && . "$HOME/.bashrc"
__hive_git_branch() {
    command git --no-optional-locks rev-parse --abbrev-ref HEAD 2>/dev/null | head -n 1
}
__hive_prompt() {
    local status=$?
    local branch
    branch="$(__hive_git_branch)"
    PS1='\[\e[96m\]\u\[\e[0m\] \[\e[94m\]\w\[\e[0m\]'
    if [ -n "$branch" ]; then
        PS1="$PS1 \[\e[92m\]($branch)\[\e[0m\]"
    fi
    if [ "$status" -ne 0 ]; then
        PS1="$PS1\n\[\e[91m\]❯\[\e[0m\] "
    else
        PS1="$PS1\n\[\e[95m\]❯\[\e[0m\] "
    fi
}
PROMPT_COMMAND="__hive_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
"##;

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

/// Add Hive's prompt to a shell we know how to start. Unknown shells are left
/// exactly as the user configured them.
pub fn with_prompt(mut spec: ShellSpec) -> ShellSpec {
    let stem = Path::new(&spec.program)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match stem.as_str() {
        "pwsh" | "powershell" => {
            let has = |flag: &str| spec.args.iter().any(|arg| arg.eq_ignore_ascii_case(flag));
            let has_noexit = has("-noexit");
            let has_policy = has("-executionpolicy");
            // Never override a command or script the user asked for.
            if has("-command") || has("-file") || has("-encodedcommand") {
                log::info!("prompt: {} starts its own command", spec.program.display());
                return spec;
            }
            if !has_noexit {
                spec.args.push("-NoExit".to_string());
            }
            if !has_policy {
                spec.args.push("-ExecutionPolicy".to_string());
                spec.args.push("Bypass".to_string());
            }
            spec.args.push("-Command".to_string());
            spec.args.push(POWERSHELL_PROMPT.trim().to_string());
        }
        "bash" => {
            // A one-shot command or an explicit rc file keeps its own prompt.
            if spec
                .args
                .iter()
                .any(|arg| matches!(arg.as_str(), "-c" | "--rcfile" | "--norc" | "--noprofile"))
            {
                log::info!("prompt: {} starts its own command", spec.program.display());
                return spec;
            }
            let Some(script) = write_prompt_script("hive-prompt.bash", BASH_PROMPT) else {
                return spec;
            };
            spec.args.push("--rcfile".to_string());
            spec.args.push(script.display().to_string());
        }
        _ => log::info!("prompt: no integration for {}", spec.program.display()),
    }
    spec
}

/// Write an integration script beside other per-user temp data; identical
/// contents are left alone so repeated sessions do not touch the disk.
fn write_prompt_script(name: &str, text: &str) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("hive-deck").join("shell");
    if let Err(error) = fs::create_dir_all(&dir) {
        log::warn!("prompt: cannot create {}: {error}", dir.display());
        return None;
    }
    let path = dir.join(name);
    if fs::read_to_string(&path).is_ok_and(|existing| existing == text) {
        return Some(path);
    }
    match fs::write(&path, text) {
        Ok(()) => Some(path),
        Err(error) => {
            log::warn!("prompt: cannot write {}: {error}", path.display());
            None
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

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(program: &str, args: &[&str]) -> ShellSpec {
        ShellSpec {
            program: PathBuf::from(program),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            label: "test".into(),
        }
    }

    #[test]
    fn powershell_gets_an_interactive_startup_script() {
        let spec = with_prompt(spec("pwsh.exe", &["-NoLogo"]));
        assert!(spec.args.iter().any(|arg| arg == "-NoLogo"));
        assert!(spec.args.iter().any(|arg| arg == "-NoExit"));
        assert!(spec.args.iter().any(|arg| arg == "-ExecutionPolicy"));
        let at = spec
            .args
            .iter()
            .position(|arg| arg == "-Command")
            .expect("a command");
        assert!(spec.args[at + 1].contains("function global:prompt"));
    }

    #[test]
    fn a_custom_powershell_command_is_not_replaced() {
        let spec = with_prompt(spec("powershell.exe", &["-NoLogo", "-Command", "Get-Date"]));
        assert_eq!(spec.args, ["-NoLogo", "-Command", "Get-Date"]);
    }

    #[test]
    fn bash_gets_a_rcfile_unless_it_has_one() {
        let prompted = with_prompt(spec("bash", &["-l"]));
        assert!(prompted.args.iter().any(|arg| arg == "--rcfile"));
        let kept = with_prompt(spec("bash", &["--rcfile", "mine"]));
        assert_eq!(kept.args, ["--rcfile", "mine"]);
    }

    #[test]
    fn an_unknown_shell_is_left_alone() {
        let spec = with_prompt(spec("fish", &["-l"]));
        assert_eq!(spec.args, ["-l"]);
    }
}
