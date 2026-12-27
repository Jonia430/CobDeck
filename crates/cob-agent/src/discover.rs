//! Local agent discovery and version probing.
//!
//! Discovery is intentionally synchronous: callers run it on a worker thread.
//! Version probes are capped at 1.8s and 64 KiB, and never inherit secrets from
//! the parent environment.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;

use crate::definition::{AgentDefinition, AgentRef, AgentSource, RegistryAgent};

pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1800);
pub const PROBE_LIMIT: u64 = 64 * 1024;
const ACTIVE_VERSION_TTL: Duration = Duration::from_secs(10 * 60);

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
    // Some CLIs rename their binary between releases (Kiro: `kiro` /
    // `kiro-cli`). Try the catalog aliases before declaring the agent missing.
    let Some(path) = searchable_bins(definition)
        .into_iter()
        .find_map(|bin| find_executable(bin, options))
    else {
        return AgentView {
            agent: agent.clone(),
            installed: false,
            path: None,
            version: None,
            health: AgentHealth::Missing,
        };
    };

    let should_probe = definition.launch.is_none();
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
    let is_windows_script = cfg!(windows)
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
            });
    let mut command = if is_windows_script {
        Command::new("cmd.exe")
    } else {
        Command::new(path)
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
        if is_windows_script {
            command
                .args(["/d", "/s", "/c"])
                .raw_arg(format!("\"\"{}\" --version\"", path.display()));
        } else {
            command.arg("--version");
        }
    }
    #[cfg(not(windows))]
    {
        command.arg("--version");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_minimal_env(&mut command);

    let Ok(mut child) = command.spawn() else {
        return Probe::Failed;
    };
    let stdout_reader = child
        .stdout
        .take()
        .map(|stdout| std::thread::spawn(move || drain_capped(stdout)));
    let stderr_reader = child
        .stderr
        .take()
        .map(|stderr| std::thread::spawn(move || drain_capped(stderr)));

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

    // A failing `--version` is not a version: checking the exit code after
    // reading the first line let a wrapper's error text pose as one.
    if !status.success() {
        return Probe::Failed;
    }
    if let Some(line) = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("warning"))
    {
        let version: String = line.chars().take(120).collect();
        return Probe::Version(version);
    }
    Probe::NoVersion
}

/// Extract the first semantic version from normal CLI version text.
///
/// Agent CLIs commonly print `claude 2.1.316`, `codex-cli 0.50.0`, or a
/// version followed by build metadata. Keeping only the numeric version makes
/// manifest ranges portable across those labels.
pub fn extract_agent_version(text: &str) -> Option<String> {
    static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^0-9])(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)")
            .expect("valid agent version regex")
    });
    VERSION_RE
        .captures(text)
        .and_then(|captures| captures.get(1))
        .map(|version| version.as_str().to_string())
}

static ACTIVE_VERSIONS: LazyLock<Mutex<HashMap<(String, u32, String), (Instant, Option<String>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn active_version_key(agent: &AgentRef, pid: u32) -> (String, u32, String) {
    (agent.id.clone(), pid, agent.command.clone())
}

/// Apply a version already learned for this exact running process without
/// spawning another probe. Process watchers call this on every scan.
pub fn apply_cached_agent_version(agent: &mut AgentRef, pid: u32) {
    if agent.version.is_some() {
        return;
    }
    agent.version = ACTIVE_VERSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&active_version_key(agent, pid))
        .filter(|(at, _)| at.elapsed() < ACTIVE_VERSION_TTL)
        .and_then(|(_, version)| version.clone());
}

/// Probe the running client version, caching both success and failure for this
/// pid. The process watcher should report the unversioned Agent first, then
/// call this on its worker thread so version detection never delays the badge.
pub fn probe_local_agent_version(agent: &AgentRef, pid: u32) -> Option<String> {
    let key = active_version_key(agent, pid);
    if let Some((_at, version)) = ACTIVE_VERSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .filter(|(at, _)| at.elapsed() < ACTIVE_VERSION_TTL)
    {
        return version.clone();
    }
    let Some(path) = find_executable(&agent.command, &DiscoveryOptions::default()) else {
        ACTIVE_VERSIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, (Instant::now(), None));
        return None;
    };
    let version = match probe_version(&path) {
        Probe::Version(text) => extract_agent_version(&text),
        Probe::NoVersion | Probe::Failed => None,
    };
    ACTIVE_VERSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, (Instant::now(), version.clone()));
    version
}

/// Keep the first [`PROBE_LIMIT`] bytes of a pipe, then discard the rest.
///
/// Stopping at the limit left a chatty program blocked on a full pipe (it was
/// killed by the timeout and reported as failed), and the reader thread never
/// saw EOF.
fn drain_capped(mut reader: impl Read) -> String {
    let mut text = String::new();
    let mut limited = reader.by_ref().take(PROBE_LIMIT);
    let _ = limited.read_to_string(&mut text);
    let mut sink = std::io::sink();
    let _ = std::io::copy(&mut reader, &mut sink);
    text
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

/// Executable names a definition can install as: the catalog binary first,
/// then every alias that is a bare name. Shared by local discovery and the
/// remote PATH probe so both sides agree on what counts as installed.
pub fn searchable_bins(definition: &AgentDefinition) -> Vec<&str> {
    let mut bins = vec![definition.bin.as_str()];
    for alias in &definition.aliases {
        if is_searchable_alias(alias) && !bins.contains(&alias.as_str()) {
            bins.push(alias.as_str());
        }
    }
    bins
}

/// Aliases are also used for process matching; only bare executable names can
/// be looked up on PATH (`@scope/pkg`, `herdr:pi`, `kimi code` cannot).
fn is_searchable_alias(alias: &str) -> bool {
    !alias.is_empty()
        && !alias.contains(' ')
        && !alias.contains('/')
        && !alias.contains('\\')
        && !alias.contains(':')
        && !alias.starts_with('@')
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
        // A configured absolute path may omit the Windows executable suffix
        // (`...\npm\claude` instead of `...\npm\claude.cmd`); the shell would
        // still find it, so discovery must try PATHEXT here too.
        return direct_candidates(&direct)
            .into_iter()
            .find_map(|candidate| executable_candidate(&candidate));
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
        if let Some(path) = direct_candidates(&dir.join(bin))
            .into_iter()
            .find_map(|candidate| executable_candidate(&candidate))
        {
            return Some(path);
        }
    }
    None
}

/// npm installs an extensionless POSIX shell shim beside its Windows .cmd
/// launcher. Prefer the launchers in PATHEXT order in the same directory.
fn direct_candidates(path: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if cfg!(windows) && path.extension().is_none() {
        for ext in pathext() {
            let mut name = path.as_os_str().to_owned();
            name.push(ext);
            candidates.push(PathBuf::from(name));
        }
    }
    candidates.push(path.to_path_buf());
    candidates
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
    // cmd.exe cannot run the verbatim \\?\ drive paths returned by
    // canonicalize. Keep a normal absolute path for batch launchers.
    #[cfg(windows)]
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        return std::path::absolute(path).ok();
    }
    std::fs::canonicalize(path)
        .ok()
        .or_else(|| Some(path.to_path_buf()))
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
    fn the_version_probe_drains_past_its_cap() {
        struct Counting<R> {
            inner: R,
            read: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }
        impl<R: Read> Read for Counting<R> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let count = self.inner.read(buffer)?;
                self.read
                    .fetch_add(count, std::sync::atomic::Ordering::Relaxed);
                Ok(count)
            }
        }

        let payload = vec![b'a'; (PROBE_LIMIT + 4096) as usize];
        let read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let text = drain_capped(Counting {
            inner: std::io::Cursor::new(&payload),
            read: read.clone(),
        });
        assert_eq!(text.len() as u64, PROBE_LIMIT, "the text must stay capped");
        // The whole pipe was consumed, so the writer cannot block on a full one.
        assert_eq!(
            read.load(std::sync::atomic::Ordering::Relaxed),
            payload.len()
        );
    }

    #[test]
    fn semantic_versions_are_extracted_from_cli_labels() {
        assert_eq!(
            extract_agent_version("claude 2.1.316").as_deref(),
            Some("2.1.316")
        );
        assert_eq!(
            extract_agent_version("codex-cli 0.50.0-beta.2\n").as_deref(),
            Some("0.50.0-beta.2")
        );
        assert_eq!(extract_agent_version("version unknown"), None);
    }

    #[test]
    fn missing_binary_is_not_found() {
        let options = DiscoveryOptions {
            project_root: None,
            extra_path: None,
        };
        assert!(find_executable("cobdeck-definitely-missing-agent", &options).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn an_absolute_path_without_extension_finds_the_pathext_binary() {
        // Keep the fixture inside the workspace: the test sandbox may deny
        // creating files under the system temp directory.
        let dir = std::env::current_dir().unwrap().join(format!(
            "target-pathext-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("cobdeck-fake-agent.CMD");
        std::fs::write(&script, "@echo off\r\n").unwrap();
        let options = DiscoveryOptions {
            project_root: None,
            extra_path: None,
        };
        std::fs::write(dir.join("cobdeck-fake-agent"), "#!/bin/sh\n").unwrap();
        let found = find_executable(dir.join("cobdeck-fake-agent").to_str().unwrap(), &options);
        let via_path = find_executable(
            "cobdeck-fake-agent",
            &DiscoveryOptions {
                project_root: Some(&dir),
                extra_path: None,
            },
        );
        assert_eq!(via_path, found);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            found.map(|path| path.file_name().unwrap().to_string_lossy().to_uppercase()),
            Some("COBDECK-FAKE-AGENT.CMD".to_string())
        );
    }

    #[cfg(windows)]
    #[test]
    fn version_probe_runs_cmd_shims_through_cmd_exe() {
        let dir = std::env::current_dir().unwrap().join(format!(
            "target version shim test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("agent.cmd");
        std::fs::write(&script, "@echo off\r\necho agent 2.3.4\r\n").unwrap();
        assert!(matches!(
            probe_version(&executable_candidate(&script).unwrap()),
            Probe::Version(ref value) if value.contains("2.3.4")
        ));
        let _ = std::fs::remove_dir_all(&dir);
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
    fn searchable_bins_include_renamed_aliases_only() {
        let definition = crate::definition::builtin_catalog()
            .into_iter()
            .find(|definition| definition.id == "kiro")
            .expect("kiro is in the catalog");
        assert_eq!(searchable_bins(&definition), vec!["kiro-cli", "kiro"]);
    }

    #[test]
    fn bundled_demo_is_not_listed_as_an_agent() {
        let registry = crate::definition::resolve_registry(&[], &[]);
        assert!(
            !registry
                .iter()
                .any(|agent| agent.definition.id == cob_brand::DEMO_AGENT),
            "the demo binary must stay out of the agent list"
        );
    }
}
