//! Resolve a sensible interactive shell for the current platform.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::StarshipLaunch;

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
catch { try { Set-PSReadLineOption -HistorySaveStyle SaveNothing } catch {} } } } catch {};";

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
                return ShellSpec {
                    program: path,
                    args,
                    env: Vec::new(),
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
                let label = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .map(shell_label)
                    .unwrap_or_else(|| "shell".to_string());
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
            label: "sh".to_string(),
        }
    }
}

/// Start `spec` with Starship's prompt. PowerShell and Bash are supported;
/// cmd.exe and unknown shells keep their own prompt.
pub fn with_starship(mut spec: ShellSpec, starship: &StarshipLaunch) -> ShellSpec {
    let stem = Path::new(&spec.program)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let slug = cob_brand::SLUG;
    let psreadline = PSREADLINE_EMACS.as_str();
    match stem.as_str() {
        "pwsh" | "powershell" => {
            let has = |flag: &str| spec.args.iter().any(|arg| arg.eq_ignore_ascii_case(flag));
            // Never replace a command or script the user asked for.
            if has("-command") || has("-file") || has("-encodedcommand") {
                log::info!(
                    "starship: {} starts its own command",
                    spec.program.display()
                );
                return spec;
            }
            let has_noexit = has("-noexit");
            let has_policy = has("-executionpolicy");
            if !has_noexit {
                spec.args.push("-NoExit".to_string());
            }
            if !has_policy {
                spec.args.push("-ExecutionPolicy".to_string());
                spec.args.push("Bypass".to_string());
            }
            let exe = starship.exe.to_string_lossy().replace('\'', "''");
            spec.args.push("-Command".to_string());
            // Call `starship prompt` directly instead of `starship init
            // powershell`: the init script uses .NET APIs that some Windows
            // application-control policies refuse in ConstrainedLanguage.
            //
            // Starship writes UTF-8, while Windows PowerShell decodes native
            // command output with the console code page (GBK on a Chinese
            // system) and refuses `[Console]::OutputEncoding = ...` in
            // ConstrainedLanguage. Redirect Starship's bytes to a file with
            // cmd.exe and read it back explicitly as UTF-8; this needs no
            // property setters and works in both language modes. The file lives
            // beside Starship's cache because the app state directory is
            // writable even when TEMP is restricted. Join the output because
            // PowerShell's prompt only renders the first object a function
            // returns, and Starship emits a leading blank.
            //
            // Keep the profile's original prompt before replacing it. The app
            // writes `.cobdeck-prompt-disabled` when the user selects System, and
            // this function then delegates back to that prompt on its next
            // redraw instead of requiring a new shell.
            spec.args.push(format!(
                "{psreadline} $global:__cobdeck_original_prompt = if (Test-Path Function:\\prompt) {{ $function:prompt }} else {{ $null }}; \
                 function global:prompt {{ \
                 if (Test-Path (Join-Path $env:STARSHIP_CACHE '.{slug}-prompt-disabled')) {{ \
                 if ($null -ne $global:__cobdeck_original_prompt) {{ & $global:__cobdeck_original_prompt }} else {{ \"PS $($executionContext.SessionState.Path.CurrentLocation)$('>' * ($nestedPromptLevel + 1)) \" }}; \
                 return \
                 }}; \
                 $ok = $?; $status = if ($ok) {{ 0 }} else {{ 1 }}; \
                 $file = Join-Path $env:STARSHIP_CACHE (\"{slug}-prompt-\" + $PID + \".txt\"); \
                 $cmd = '\"\"' + '{exe}' + '\" prompt --status ' + $status + ' > \"' + $file + '\" 2>nul\"'; \
                 & cmd.exe /d /c $cmd; \
                 $out = Get-Content -LiteralPath $file -Raw -Encoding UTF8 -ErrorAction SilentlyContinue; \
                 Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue; \
                 if ($null -eq $out) {{ '' }} else {{ $out -replace \"(`r`n|`n|`r)+$\", '' }} }}"
            ));
            add_starship_env(&mut spec, starship, "powershell");
        }
        "bash" => {
            // A one-shot command or an explicit rc file keeps its own prompt.
            if spec
                .args
                .iter()
                .any(|arg| matches!(arg.as_str(), "-c" | "--rcfile" | "--norc" | "--noprofile"))
            {
                log::info!(
                    "starship: {} starts its own command",
                    spec.program.display()
                );
                return spec;
            }
            if starship
                .cache
                .join(format!(".{slug}-prompt-disabled"))
                .exists()
            {
                log::info!("starship: system prompt selected for bash");
                return spec;
            }
            let exe = posix_quote(&starship.exe.to_string_lossy());
            // Windows PowerShell can switch between System and Starship at
            // runtime through the marker. Bash only reads this rcfile at
            // startup, so skip Starship init when the app starts in System
            // mode; a new Bash session picks up a later theme switch.
            let script = format!(
                "[ -f \"$HOME/.bashrc\" ] && . \"$HOME/.bashrc\"\n\
                 if [ ! -f \"$STARSHIP_CACHE/.{slug}-prompt-disabled\" ]; then eval \"$({exe} init bash)\"; fi\n"
            );
            let Some(path) = write_prompt_script(&format!("{slug}-starship.bash"), &script) else {
                return spec;
            };
            spec.args.push("--rcfile".to_string());
            spec.args.push(path.display().to_string());
            add_starship_env(&mut spec, starship, "bash");
        }
        _ => log::info!(
            "starship: no prompt integration for {}",
            spec.program.display()
        ),
    }
    spec
}

/// Give an interactive PowerShell the line-editing keys of a Linux shell.
/// A session that already starts its own `-Command`/`-File` keeps it, since
/// the caller asked for that exact command.
pub fn with_readline(mut spec: ShellSpec) -> ShellSpec {
    let stem = Path::new(&spec.program)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(stem.as_str(), "pwsh" | "powershell") {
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

fn add_starship_env(spec: &mut ShellSpec, starship: &StarshipLaunch, shell: &str) {
    spec.env.push((
        "STARSHIP_CONFIG".to_string(),
        starship.config.to_string_lossy().into_owned(),
    ));
    spec.env
        .push(("STARSHIP_SHELL".to_string(), shell.to_string()));
    spec.env.push((
        "STARSHIP_CACHE".to_string(),
        starship.cache.to_string_lossy().into_owned(),
    ));
    // Starship otherwise tries ~/.cache and can print a permission warning.
    spec.env
        .push(("STARSHIP_LOG".to_string(), "off".to_string()));

    if let Some(dir) = starship.exe.parent() {
        let mut paths = vec![dir.to_path_buf()];
        if let Some(old) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&old));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            spec.env
                .push(("PATH".to_string(), joined.to_string_lossy().into_owned()));
        }
    }
}

/// Quote one argument for a POSIX shell (single quotes, embedded quotes
/// escaped). The UI builds its remote command lines with the same function, so
/// there is exactly one quoting rule: `cob_session::posix_quote`.
pub fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Write an integration script beside other per-user temp data; identical
/// contents are left alone so repeated sessions do not touch the disk.
fn write_prompt_script(name: &str, text: &str) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(cob_brand::SLUG).join("shell");
    if let Err(error) = fs::create_dir_all(&dir) {
        log::warn!("starship: cannot create {}: {error}", dir.display());
        return None;
    }
    let path = dir.join(name);
    if fs::read_to_string(&path).is_ok_and(|existing| existing == text) {
        return Some(path);
    }
    match fs::write(&path, text) {
        Ok(()) => Some(path),
        Err(error) => {
            log::warn!("starship: cannot write {}: {error}", path.display());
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

#[cfg(windows)]
fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

#[cfg(windows)]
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
            env: Vec::new(),
            label: "test".into(),
        }
    }

    fn launch() -> StarshipLaunch {
        StarshipLaunch {
            exe: PathBuf::from("C:\\tools\\starship.exe"),
            config: PathBuf::from("C:\\state\\presets\\default.toml"),
            cache: PathBuf::from("C:\\state\\cache"),
        }
    }

    #[test]
    fn powershell_starts_starship() {
        let spec = with_starship(spec("pwsh.exe", &["-NoLogo"]), &launch());
        assert!(spec.args.iter().any(|arg| arg == "-NoExit"));
        assert!(spec.args.iter().any(|arg| arg == "-ExecutionPolicy"));
        let at = spec
            .args
            .iter()
            .position(|arg| arg == "-Command")
            .expect("a command");
        assert!(spec.args[at + 1].contains("prompt --status"));
        assert!(spec.args[at + 1].contains("Get-Content"));
        assert!(spec.args[at + 1].contains("-Encoding UTF8"));
        assert!(spec.args[at + 1].contains("Set-PSReadLineOption -EditMode Emacs"));
        assert!(spec.args[at + 1].contains("Ctrl+LeftArrow"));
        assert!(spec.args[at + 1].contains("Ctrl+RightArrow"));
        assert!(spec.args[at + 1].contains(cob_brand::STATE_DIR_ENV));
        assert!(!spec.args[at + 1].contains("[Console]::OutputEncoding"));
        assert!(spec.env.iter().any(|(key, _)| key == "STARSHIP_CONFIG"));
        assert!(spec.env.iter().any(|(key, _)| key == "PATH"));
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
    fn starship_and_readline_share_one_command() {
        let spec = with_readline(with_starship(spec("pwsh.exe", &["-NoLogo"]), &launch()));
        assert_eq!(spec.args.iter().filter(|arg| *arg == "-Command").count(), 1);
    }

    #[test]
    fn a_custom_powershell_command_is_not_replaced() {
        let spec = with_starship(
            spec("powershell.exe", &["-NoLogo", "-Command", "Get-Date"]),
            &launch(),
        );
        assert_eq!(spec.args, ["-NoLogo", "-Command", "Get-Date"]);
    }

    #[test]
    fn bash_sources_starship_from_an_rcfile() {
        let prompted = with_starship(spec("bash", &["-l"]), &launch());
        assert!(prompted.args.iter().any(|arg| arg == "--rcfile"));
        let kept = with_starship(spec("bash", &["--rcfile", "mine"]), &launch());
        assert_eq!(kept.args, ["--rcfile", "mine"]);
    }

    #[test]
    fn bash_skips_starship_when_system_is_selected() {
        let cache = std::env::temp_dir().join(format!("cobdeck-bash-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).unwrap();
        fs::write(
            cache.join(format!(".{}-prompt-disabled", cob_brand::SLUG)),
            b"1",
        )
        .unwrap();
        let system = StarshipLaunch {
            exe: PathBuf::from("C:\\tools\\starship.exe"),
            config: PathBuf::from("C:\\state\\current.toml"),
            cache: cache.clone(),
        };
        let spec = with_starship(spec("bash", &["-l"]), &system);
        assert_eq!(spec.args, ["-l"]);
        assert!(spec.env.is_empty());
        let _ = fs::remove_dir_all(&cache);
    }

    #[test]
    fn cmd_and_unknown_shells_are_left_alone() {
        let cmd = with_starship(spec("cmd.exe", &[]), &launch());
        assert!(cmd.args.is_empty());
        assert!(cmd.env.is_empty());

        let fish = with_starship(spec("fish", &["-l"]), &launch());
        assert_eq!(fish.args, ["-l"]);
        assert!(fish.env.is_empty());
    }

    #[test]
    fn posix_paths_with_quotes_are_safe() {
        assert_eq!(
            posix_quote("C:\\a b\\starship.exe"),
            "'C:\\a b\\starship.exe'"
        );
        assert_eq!(posix_quote("a'b"), "'a'\\''b'");
    }
}
