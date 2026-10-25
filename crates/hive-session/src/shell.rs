//! Resolve a sensible interactive shell for the current platform.

use std::fs;
use std::path::{Path, PathBuf};

use crate::StarshipLaunch;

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
            spec.args.push(format!(
                "function global:prompt {{ $ok = $?; $status = if ($ok) {{ 0 }} else {{ 1 }}; \
                 $file = Join-Path $env:STARSHIP_CACHE (\"hive-prompt-\" + $PID + \".txt\"); \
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
            let exe = posix_quote(&starship.exe.to_string_lossy());
            let script = format!(
                "[ -f \"$HOME/.bashrc\" ] && . \"$HOME/.bashrc\"\neval \"$({exe} init bash)\"\n"
            );
            let Some(path) = write_prompt_script("hive-starship.bash", &script) else {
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

fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Write an integration script beside other per-user temp data; identical
/// contents are left alone so repeated sessions do not touch the disk.
fn write_prompt_script(name: &str, text: &str) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("hive-deck").join("shell");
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
        assert!(!spec.args[at + 1].contains("[Console]::OutputEncoding"));
        assert!(spec.env.iter().any(|(key, _)| key == "STARSHIP_CONFIG"));
        assert!(spec.env.iter().any(|(key, _)| key == "PATH"));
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
