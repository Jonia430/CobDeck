//! Local agent discovery and version probing.
//!
//! Discovery is intentionally synchronous: callers run it on a worker thread.
//! Version probes are capped at 1.8s and 64 KiB, and never inherit secrets from
//! the parent environment.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::definition::{AgentDefinition, AgentSource, RegistryAgent};

pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1800);
pub const PROBE_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentHealth {
    Ok,
    Missing,
    ProbeFailed,
}

#[derive(Clone, Debug)]
pub struct AgentView {
    pub agent: RegistryAgent,
    pub installed: bool,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub health: AgentHealth,
}

impl AgentView {
    pub fn id(&self) -> &str {
        &self.agent.definition.id
    }

    pub fn enabled(&self) -> bool {
        self.agent.enabled
    }

    pub fn demo(&self) -> bool {
        self.agent.demo
    }
}

pub struct DiscoveryOptions<'a> {
    pub project_root: Option<&'a Path>,
    pub extra_path: Option<&'a str>,
}

impl Default for DiscoveryOptions<'_> {
    fn default() -> Self {
        Self {
            project_root: None,
            extra_path: None,
        }
    }
}

pub fn discover_local(registry: &[RegistryAgent], options: DiscoveryOptions<'_>) -> Vec<AgentView> {
    registry
        .iter()
        .map(|agent| discover_one(agent, &options))
        .collect()
}

fn discover_one(agent: &RegistryAgent, options: &DiscoveryOptions<'_>) -> AgentView {
    let definition = &agent.definition;
    if agent.demo {
        if let Some(path) = demo_path(options.project_root) {
            return AgentView {
                agent: agent.clone(),
                installed: true,
                path: Some(path),
                version: Some("built-in".to_string()),
                health: AgentHealth::Ok,
            };
        }
    }

    let Some(path) = find_executable(&definition.bin, options) else {
        return AgentView {
            agent: agent.clone(),
            installed: false,
            path: None,
            version: None,
            health: AgentHealth::Missing,
        };
    };

    if agent.demo {
        return AgentView {
            agent: agent.clone(),
            installed: true,
            version: Some("built-in".to_string()),
            path: Some(path),
            health: AgentHealth::Ok,
        };
    }

    let should_probe = definition.launch.is_none()
        && !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    let (version, health) = if should_probe {
        match probe_version(&path) {
            Probe::Version(version) => (Some(version), AgentHealth::Ok),
            Probe::NoVersion => (None, AgentHealth::Ok),
            Probe::Failed => (None, AgentHealth::ProbeFailed),
        }
    } else {
        (None, AgentHealth::Ok)
    };

    AgentView {
        agent: agent.clone(),
        installed: true,
        path: Some(path),
        version,
        health,
    }
}

enum Probe {
    Version(String),
    NoVersion,
    Failed,
}

fn probe_version(path: &Path) -> Probe {
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_minimal_env(&mut command);

    let Ok(mut child) = command.spawn() else {
        return Probe::Failed;
    };
    let stdout_reader = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let mut stdout = stdout;
            let _ = stdout.by_ref().take(PROBE_LIMIT).read_to_string(&mut text);
            text
        })
    });
    let stderr_reader = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let mut stderr = stderr;
            let _ = stderr.by_ref().take(PROBE_LIMIT).read_to_string(&mut text);
            text
        })
    });

    let Some(status) = wait_with_timeout(&mut child, PROBE_TIMEOUT) else {
        let _ = child.kill();
        let _ = child.wait();
        if let Some(reader) = stdout_reader {
            let _ = reader.join();
        }
        if let Some(reader) = stderr_reader {
            let _ = reader.join();
        }
        return Probe::Failed;
    };

    let mut output = stdout_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    output.push_str(
        &stderr_reader
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default(),
    );

    if let Some(line) = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("warning"))
    {
        let version: String = line.chars().take(120).collect();
        return Probe::Version(version);
    }
    if status.success() {
        Probe::NoVersion
    } else {
        Probe::Failed
    }
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => return None,
            Err(_) => return None,
        }
    }
}

fn apply_minimal_env(command: &mut Command) {
    let keep: &[&str] = if cfg!(windows) {
        &[
            "SYSTEMROOT",
            "WINDIR",
            "COMSPEC",
            "PATH",
            "PATHEXT",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "HOME",
        ]
    } else {
        &[
            "PATH", "HOME", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TMPDIR",
        ]
    };
    let saved: Vec<(String, OsString)> = keep
        .iter()
        .filter_map(|key| std::env::var_os(key).map(|value| ((*key).to_string(), value)))
        .collect();
    command.env_clear();
    for (key, value) in saved {
        command.env(key, value);
    }
}

fn demo_path(project_root: Option<&Path>) -> Option<PathBuf> {
    let root = project_root?;
    let demo = cob_brand::DEMO_AGENT;
    let bin = root.join("bin");
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".ps1", ""]
    } else {
        &["", ".sh"]
    };
    for extension in extensions {
        let path = bin.join(format!("{demo}{extension}"));
        if path.is_file() {
            return Some(path);
        }
    }
    let exe = if cfg!(windows) {
        format!("{demo}.exe")
    } else {
        demo.to_string()
    };
    for profile in ["debug", "release"] {
        let path = root.join("target").join(profile).join(&exe);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

pub fn find_executable(bin: &str, options: &DiscoveryOptions<'_>) -> Option<PathBuf> {
    if bin.trim().is_empty() {
        return None;
    }
    let candidate = Path::new(bin);
    if candidate.is_absolute() || bin.contains('/') || bin.contains('\\') {
        let direct = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            options
                .project_root
                .map(|root| root.join(candidate))
                .unwrap_or_else(|| candidate.to_path_buf())
        };
        return executable_candidate(&direct);
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(root) = options.project_root {
        dirs.push(root.to_path_buf());
        dirs.push(root.join("bin"));
        dirs.push(root.join("node_modules").join(".bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".npm-global").join("bin"));
    }
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("cursor")
                    .join("resources")
                    .join("app")
                    .join("bin"),
            );
        }
    } else {
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
    }
    let extra = options
        .extra_path
        .map(str::to_string)
        .or_else(|| std::env::var(cob_brand::AGENT_PATH_ENV).ok());
    if let Some(extra) = extra {
        dirs.extend(std::env::split_paths(&extra));
    }

    let mut seen = std::collections::HashSet::new();
    for dir in dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        if let Some(path) = executable_candidate(&dir.join(bin)) {
            return Some(path);
        }
        if cfg!(windows) && !has_extension(bin) {
            for ext in pathext() {
                let candidate = dir.join(format!("{bin}{ext}"));
                if let Some(path) = executable_candidate(&candidate) {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn executable_candidate(path: &Path) -> Option<PathBuf> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    std::fs::canonicalize(path)
        .ok()
        .or_else(|| Some(path.to_path_buf()))
}

fn has_extension(bin: &str) -> bool {
    Path::new(bin).extension().is_some()
}

fn pathext() -> Vec<String> {
    let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    raw.split(';')
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(|ext| {
            if ext.starts_with('.') {
                ext.to_string()
            } else {
                format!(".{ext}")
            }
        })
        .collect()
}

/// A convenience helper for callers that only have definitions.
pub fn registry_from_definitions(
    definitions: &[AgentDefinition],
    disabled: &[String],
) -> Vec<RegistryAgent> {
    crate::definition::resolve_registry(definitions, disabled)
}

/// Keep user-facing source labels in one place.
pub fn source_label(source: AgentSource) -> &'static str {
    match source {
        AgentSource::Builtin => "builtin",
        AgentSource::User => "user",
        AgentSource::Process => "process",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binary_is_not_found() {
        let options = DiscoveryOptions {
            project_root: None,
            extra_path: None,
        };
        assert!(find_executable("cobdeck-definitely-missing-agent", &options).is_none());
    }

    #[test]
    fn absolute_missing_path_is_not_found() {
        let options = DiscoveryOptions {
            project_root: None,
            extra_path: None,
        };
        let path = if cfg!(windows) {
            r"C:\cobdeck\definitely-missing.exe"
        } else {
            "/cobdeck/definitely-missing"
        };
        assert!(find_executable(path, &options).is_none());
    }

    #[test]
    fn demo_is_found_when_shipped() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap();
        if !root.join("bin").is_dir() {
            return;
        }
        let registry = crate::definition::resolve_registry(&[], &[]);
        let views = discover_local(
            &registry,
            DiscoveryOptions {
                project_root: Some(root),
                extra_path: None,
            },
        );
        let demo = views
            .iter()
            .find(|view| view.agent.definition.id == "cobdeck-demo")
            .unwrap();
        assert!(demo.installed);
    }
}
