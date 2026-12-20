//! Resolve a sensible interactive shell for the current platform.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// PowerShell ships PSReadLine with Windows-style bindings: Ctrl+A selects the
/// whole line and Ctrl+K/U are unbound. Emacs mode exposes the readline chords
/// Linux terminal users expect (beginning/end of line, kill/yank, history).
///
/// Ctrl+Left/Right are bound to word motion so the pane can send the standard
/// xterm `CSI 1;5 D/C` sequences that bash and zsh map to backward/forward
/// word. PSReadLine 2.0 leaves those chords unbound, which would make the same
/// key strokes a no-op locally.
///
/// PSReadLine saves history under `%APPDATA%`, which restricted launches (a
/// sandbox, an application-control policy, a roaming profile that cannot be
/// written) deny. It then prints "error reading or writing history file" after
/// every command. Probe the configured path once, and only when it is not
/// writable move history to the app state directory (or TEMP); a writable
/// default keeps sharing history with standalone PowerShell.
///
/// PowerShell keeps its location in the runspace, so a `cd` never reaches the
/// process cwd that `SessionHandle::current_dir` reads (cmd.exe and POSIX
/// shells do update theirs). The init therefore wraps the profile's prompt and
/// emits Windows Terminal's cwd contract, `OSC 9 ; 9 ; <path> BEL`, which the
/// actor scanner (`crate::osc`) lifts out of the output stream. The hook only
/// reads the location and writes; it sets no .NET property, so it still works
/// when PowerShell runs in ConstrainedLanguage.
///
/// Product names are placeholders here and filled from [`cob_brand`] once, so
/// the injected script can never drift from the rest of the app.
const PSREADLINE_EMACS_TEMPLATE: &str = "try { Import-Module PSReadLine -ErrorAction Stop; Set-PSReadLineOption -EditMode Emacs; \
try { Set-PSReadLineKeyHandler -Chord 'Ctrl+LeftArrow' -Function BackwardWord -ErrorAction Stop } catch {}; \
try { Set-PSReadLineKeyHandler -Chord 'Ctrl+RightArrow' -Function ForwardWord -ErrorAction Stop } catch {}; \
$__SLUG__History = (Get-PSReadLineOption).HistorySavePath; $__SLUG__Writable = $false; \
try { $__SLUG__Dir = Split-Path -Parent $__SLUG__History; \
if ($__SLUG__Dir) { New-Item -ItemType Directory -Force -Path $__SLUG__Dir -ErrorAction Stop | Out-Null }; \
$__SLUG__Probe = Join-Path $__SLUG__Dir ('.__SLUG__-write-' + $PID + '-' + (Get-Random)); \
Set-Content -LiteralPath $__SLUG__Probe -Value '' -ErrorAction Stop; \
Remove-Item -LiteralPath $__SLUG__Probe -Force -ErrorAction Stop; $__SLUG__Writable = $true } catch {}; \
if (-not $__SLUG__Writable) { \
$__SLUG__Dir = if ($env:__STATE_ENV__) { Join-Path $env:__STATE_ENV__ 'psreadline' } else { Join-Path $env:TEMP '__SLUG__\\psreadline' }; \
try { New-Item -ItemType Directory -Force -Path $__SLUG__Dir -ErrorAction Stop | Out-Null; \
Set-PSReadLineOption -HistorySavePath (Join-Path $__SLUG__Dir 'ConsoleHost_history.txt') } \
catch { try { Set-PSReadLineOption -HistorySaveStyle SaveNothing } catch {} } } } catch {}; \
try { $global:__SLUG__Prompt = $function:prompt; \
function global:prompt { \
if ($global:__SLUG__Prompt) { $__SLUG__Text = & $global:__SLUG__Prompt } else { $__SLUG__Text = \"PS $($ExecutionContext.SessionState.Path.CurrentLocation)$('>' * ($nestedPromptLevel + 1)) \" }; \
try { Write-Host -NoNewline ([char]27 + ']9;9;' + (Get-Location).ProviderPath + [char]7) } catch {}; \
return $__SLUG__Text } } catch {};";

static PSREADLINE_EMACS: LazyLock<String> = LazyLock::new(|| {
    PSREADLINE_EMACS_TEMPLATE
        .replace("__SLUG__", cob_brand::SLUG)
        .replace("__STATE_ENV__", cob_brand::STATE_DIR_ENV)
});

#[derive(Clone, Debug)]
pub struct ShellSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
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
            env: Vec::new(),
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
                let label = if label.trim().is_empty() {
                    shell_label(candidate).to_string()
                } else {
                    label.to_string()
                };
                return ShellSpec {
                    program: path,
                    args,
                    env: Vec::new(),
                    label,
                };
            }
        }
        let comspec = std::env::var_os("COMSPEC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("cmd.exe"));
        let label = if label.trim().is_empty() {
            shell_label("cmd.exe").to_string()
        } else {
            label.to_string()
        };
        return ShellSpec {
            label,
            program: comspec,
            args: Vec::new(),
            env: Vec::new(),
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
                let label = if label.trim().is_empty() {
                    path.file_name()
                        .and_then(|value| value.to_str())
                        .map(shell_label)
                        .map(str::to_string)
                        .unwrap_or_else(|| "shell".to_string())
                } else {
                    label.to_string()
                };
                return ShellSpec {
                    program: path,
                    args: Vec::new(),
                    env: Vec::new(),
                    label,
                };
            }
        }
        ShellSpec {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
            env: Vec::new(),
            label: if label.trim().is_empty() {
                "sh".to_string()
            } else {
                label.to_string()
            },
        }
    }
}

/// Give an interactive PowerShell the line-editing keys of a Linux shell.
/// A session that already starts its own `-Command`/`-File` keeps it, since
/// the caller asked for that exact command.
pub fn with_readline(mut spec: ShellSpec) -> ShellSpec {
    if !is_powershell(&spec.program) {
        return spec;
    }
    let has = |flag: &str| spec.args.iter().any(|arg| arg.eq_ignore_ascii_case(flag));
    let custom_command = has("-command") || has("-c") || has("-file") || has("-encodedcommand");
    if custom_command {
        return spec;
    }
    let has_noexit = has("-noexit");
    let has_policy = has("-executionpolicy");
    if !has_noexit {
        spec.args.push("-NoExit".to_string());
    }
    if cfg!(windows) && !has_policy {
        spec.args.push("-ExecutionPolicy".to_string());
        spec.args.push("Bypass".to_string());
    }
    spec.args.push("-Command".to_string());
    spec.args.push(PSREADLINE_EMACS.as_str().to_string());
    spec
}

/// Whether `program` is Windows PowerShell or PowerShell 7.
///
/// Both draw their command line with the legacy console API, which is the one
/// case where a Windows console host can report the console's default
/// background as an explicit ANSI black; see
/// `cob_term_core::TerminalOptions::black_background_is_default`.
pub fn is_powershell(program: &Path) -> bool {
    program
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|stem| matches!(stem.as_str(), "pwsh" | "powershell"))
}

/// Quote one argument for a POSIX shell (single quotes, embedded quotes
/// escaped). The UI builds its remote command lines with the same function, so
/// there is exactly one quoting rule: `cob_session::posix_quote`.
pub fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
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

#[cfg(windows)]
fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;

    // Store apps such as PowerShell 7 register App Execution Aliases as
    // reparse points under WindowsApps. portable-pty passes the resolved path
    // as `lpApplicationName` to CreateProcessW, which rejects those aliases
    // with ERROR_CANT_ACCESS_FILE, so skip them and fall back to a real exe.
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let is_store_alias = metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && path
            .components()
            .any(|component| component.as_os_str().eq_ignore_ascii_case("WindowsApps"));
    !is_store_alias
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    use std::fs;

    fn spec(program: &str, args: &[&str]) -> ShellSpec {
        ShellSpec {
            program: PathBuf::from(program),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            env: Vec::new(),
            label: "test".into(),
        }
    }

    #[test]
    fn only_powershell_is_recognised() {
        assert!(is_powershell(Path::new(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        )));
        assert!(is_powershell(Path::new("pwsh")));
        assert!(is_powershell(Path::new("PowerShell.EXE")));
        assert!(!is_powershell(Path::new("cmd.exe")));
        assert!(!is_powershell(Path::new("/bin/bash")));
        assert!(!is_powershell(Path::new("powershell-ish")));
    }

    #[test]
    fn powershell_gets_readline_emacs() {
        let spec = with_readline(spec("pwsh.exe", &["-NoLogo"]));
        assert!(spec.args.iter().any(|arg| arg == "-NoExit"));
        if cfg!(windows) {
            assert!(spec.args.iter().any(|arg| arg == "-ExecutionPolicy"));
        }
        let at = spec
            .args
            .iter()
            .position(|arg| arg == "-Command")
            .expect("a command");
        assert!(spec.args[at + 1].contains("Set-PSReadLineOption -EditMode Emacs"));
        assert!(spec.args[at + 1].contains("Ctrl+LeftArrow"));
        assert!(spec.args[at + 1].contains("Ctrl+RightArrow"));
        assert!(spec.args[at + 1].contains(cob_brand::STATE_DIR_ENV));
        assert!(spec.args[at + 1].contains("HistorySavePath"));
    }

    /// PowerShell keeps its location in the runspace, so the injected prompt
    /// must report it: the actor scans `OSC 9;9;<path>` out of the output and
    /// `SessionHandle::current_dir` prefers that report (the process cwd never
    /// follows `cd` in PowerShell).
    #[test]
    fn powershell_prompt_reports_its_location_over_osc() {
        let spec = with_readline(spec("pwsh.exe", &["-NoLogo"]));
        let at = spec
            .args
            .iter()
            .position(|arg| arg == "-Command")
            .expect("a command");
        let init = &spec.args[at + 1];
        let prompt = format!("$global:{}Prompt", cob_brand::SLUG);
        assert!(init.contains(&prompt), "the prompt hook is missing");
        assert!(init.contains("function global:prompt"));
        // Windows Terminal's cwd contract: ESC ] 9 ; 9 ; <path> BEL, emitted
        // as characters so the script itself stays plain ASCII.
        assert!(init.contains("']9;9;'"));
        assert!(init.contains("[char]27"));
        assert!(init.contains("[char]7"));
        assert!(init.contains("(Get-Location).ProviderPath"));
    }

    #[cfg(windows)]
    #[test]
    fn powershell_history_moves_when_the_default_is_unwritable() {
        let Some(program) = find_on_path("powershell.exe").or_else(|| find_on_path("pwsh.exe"))
        else {
            return;
        };
        let root = std::env::temp_dir().join(format!("cobdeck-history-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let state = root.join("state");

        let shell = with_readline(spec("powershell.exe", &["-NoLogo"]));
        let at = shell
            .args
            .iter()
            .position(|arg| arg == "-Command")
            .expect("a command");
        let init = shell.args[at + 1].clone();
        let run = |history: &Path| {
            let command = format!(
                "Import-Module PSReadLine; Set-PSReadLineOption -HistorySavePath '{}'; \
                 $env:{} = '{}'; {init}; (Get-PSReadLineOption).HistorySavePath",
                history.display(),
                cob_brand::STATE_DIR_ENV,
                state.display()
            );
            let output = std::process::Command::new(&program)
                .args(["-NoLogo", "-NoProfile", "-Command", &command])
                .output()
                .expect("run powershell");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };

        // Invalid path characters make the probe fail, the same way an
        // ACL-denied AppData directory does on a sandboxed launch.
        let denied = root.join("bad<dir>").join("ConsoleHost_history.txt");
        assert_eq!(
            run(&denied),
            state
                .join("psreadline")
                .join("ConsoleHost_history.txt")
                .display()
                .to_string()
        );

        // A writable default stays where it is so history keeps matching the
        // user's other PowerShell windows.
        let writable_dir = root.join("writable");
        fs::create_dir_all(&writable_dir).unwrap();
        let writable = writable_dir.join("ConsoleHost_history.txt");
        assert_eq!(run(&writable), writable.display().to_string());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn readline_does_not_replace_a_custom_command() {
        let spec = with_readline(spec("powershell.exe", &["-NoLogo", "-Command", "Get-Date"]));
        assert_eq!(spec.args, ["-NoLogo", "-Command", "Get-Date"]);
    }

    #[test]
    fn readline_leaves_cmd_alone() {
        let spec = with_readline(spec("cmd.exe", &[]));
        assert!(spec.args.is_empty());
    }

    #[test]
    fn posix_paths_with_quotes_are_safe() {
        assert_eq!(
            posix_quote("C:\\a b\\my tool.exe"),
            "'C:\\a b\\my tool.exe'"
        );
        assert_eq!(posix_quote("a'b"), "'a'\\''b'");
    }
}
