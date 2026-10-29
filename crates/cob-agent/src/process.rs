//! Agent attribution from a pane's process tree.
//!
//! Windows ConPTY has no Unix-style foreground process group (Herdr's Windows
//! beta documents the same limitation), so the pane falls back to scanning the
//! descendants of its shell. Attribution is deliberately narrow:
//!
//! 1. a descendant whose executable name is a registered agent;
//! 2. a script host (`node`, `bun`, `python`, …) whose command line points at a
//!    registered agent package or script;
//! 3. a shell started with a command (`sh -c claude`, `cmd /c claude`).
//!
//! Platform enumeration lives in `cob-session`; this module is pure so the
//! matching rules can be tested against synthetic trees.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};

use crate::definition::{AgentRef, RegistryAgent};
use crate::recognition::{match_executable, recognize_command};

/// Hosts that execute a script named on their command line.
const SCRIPT_HOSTS: &[&str] = &[
    "node", "nodejs", "bun", "deno", "python", "python2", "python3", "pythonw", "py",
];

/// Shells that run a command named on their command line.
const SHELL_HOSTS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "ksh",
    "mksh",
    "ash",
    "cmd",
    "powershell",
    "pwsh",
];

/// Extensions that make an argument a script instead of a flag value.
const SCRIPT_EXTENSIONS: &[&str] = &[
    ".js", ".mjs", ".cjs", ".ts", ".mts", ".cts", ".py", ".pyw", ".exe", ".cmd", ".bat", ".ps1",
];

/// One process from a platform snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent: u32,
    /// Executable file name, e.g. `node.exe`.
    pub name: String,
    /// Full command line when the platform could read it.
    pub command: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessMatchKind {
    /// The executable itself is the agent.
    Direct,
    /// A script host or shell wrapper whose arguments name the agent.
    Wrapper,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMatch {
    pub agent: AgentRef,
    pub pid: u32,
    pub name: String,
    pub kind: ProcessMatchKind,
}

/// True when classifying this executable needs its command line. Direct agent
/// binaries are matched by name, so the platform layer can skip opening them.
pub fn needs_command_line(name: &str) -> bool {
    let exe = process_name(name);
    SCRIPT_HOSTS.contains(&exe.as_str()) || SHELL_HOSTS.contains(&exe.as_str())
}

/// PIDs reachable from `root`, excluding the root itself.
pub fn descendant_pids(root: u32, processes: &[ProcessEntry]) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in processes {
        children.entry(entry.parent).or_default().push(entry.pid);
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut queue = VecDeque::from([root]);
    while let Some(pid) = queue.pop_front() {
        let Some(kids) = children.get(&pid) else {
            continue;
        };
        for &kid in kids {
            if kid != root && seen.insert(kid) {
                out.push(kid);
                queue.push_back(kid);
            }
        }
    }
    out
}

/// Pick the agent running under `root`.
///
/// The deepest matching descendant wins because that is the process closest to
/// what the pane is currently running; ties go to the later entry in snapshot
/// order, which is creation order for both Toolhelp and `/proc`.
pub fn identify_agent(
    root: u32,
    processes: &[ProcessEntry],
    registry: &[RegistryAgent],
) -> Option<ProcessMatch> {
    if !registry.iter().any(|agent| agent.enabled) {
        return None;
    }
    let depths = depths(root, processes);
    let mut best: Option<(usize, usize, ProcessMatch)> = None;
    for (order, entry) in processes.iter().enumerate() {
        // The root itself is included: a session can be started with the agent
        // as its program, and an `exec` on POSIX replaces the shell in place.
        let Some(&depth) = depths.get(&entry.pid) else {
            continue;
        };
        let Some((agent, kind)) = classify(entry, registry) else {
            continue;
        };
        let better = best.as_ref().is_none_or(|(best_depth, best_order, _)| {
            depth > *best_depth || (depth == *best_depth && order > *best_order)
        });
        if better {
            best = Some((
                depth,
                order,
                ProcessMatch {
                    agent,
                    pid: entry.pid,
                    name: entry.name.clone(),
                    kind,
                },
            ));
        }
    }
    best.map(|(_, _, found)| found)
}

fn depths(root: u32, processes: &[ProcessEntry]) -> HashMap<u32, usize> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in processes {
        children.entry(entry.parent).or_default().push(entry.pid);
    }
    let mut levels = HashMap::from([(root, 0usize)]);
    let mut queue = VecDeque::from([root]);
    while let Some(pid) = queue.pop_front() {
        let depth = levels[&pid];
        let Some(kids) = children.get(&pid) else {
            continue;
        };
        for &kid in kids {
            if let Entry::Vacant(slot) = levels.entry(kid) {
                slot.insert(depth + 1);
                queue.push_back(kid);
            }
        }
    }
    levels
}

fn classify(
    entry: &ProcessEntry,
    registry: &[RegistryAgent],
) -> Option<(AgentRef, ProcessMatchKind)> {
    let exe = process_name(&entry.name);
    if let Some(agent) = match_executable(registry, &exe) {
        return Some((agent, ProcessMatchKind::Direct));
    }
    let command = entry.command.as_deref()?;
    let tokens = tokenize_command_line(command);
    if tokens.len() < 2 {
        return None;
    }
    let argv_host = process_name(&tokens[0]);
    let script_host =
        SCRIPT_HOSTS.contains(&exe.as_str()) || SCRIPT_HOSTS.contains(&argv_host.as_str());
    let shell_host =
        SHELL_HOSTS.contains(&exe.as_str()) || SHELL_HOSTS.contains(&argv_host.as_str());
    if script_host && let Some(agent) = script_host_match(&tokens, registry) {
        return Some((agent, ProcessMatchKind::Wrapper));
    }
    if shell_host && let Some(agent) = shell_host_match(&tokens, registry) {
        return Some((agent, ProcessMatchKind::Wrapper));
    }
    None
}

fn script_host_match(tokens: &[String], registry: &[RegistryAgent]) -> Option<AgentRef> {
    let mut saw_value = false;
    for token in &tokens[1..] {
        if token.starts_with('-') {
            continue;
        }
        let first_value = !saw_value;
        saw_value = true;
        if is_path_like(token) || first_value {
            if let Some(agent) = path_matches_agent(token, registry) {
                return Some(agent);
            }
            if let Some(agent) = match_executable(registry, &script_basename(token)) {
                return Some(agent);
            }
        }
    }
    None
}

fn shell_host_match(tokens: &[String], registry: &[RegistryAgent]) -> Option<AgentRef> {
    let index = tokens
        .iter()
        .skip(1)
        .position(|token| is_command_flag(token))?
        + 1;
    let rest = tokens.get(index + 1..)?;
    if rest.is_empty() {
        return None;
    }
    // A quoted executable path keeps its spaces in one token; check the
    // basename before rebuilding a command string that would split it.
    let first = &rest[0];
    if (first.contains('/') || first.contains('\\'))
        && let Some(agent) = match_executable(registry, last_segment(first))
    {
        return Some(agent);
    }
    recognize_command(&rest.join(" "), registry)
}

fn is_command_flag(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "-c" | "-lc" | "-ic" | "-cl" | "--command" | "-command" | "/c" | "/k" | "/r"
    )
}

/// Match a script path against the registry: either the script's own name or
/// its parent directory may carry the agent name. That covers
/// `node .../node_modules/@anthropic-ai/claude-code/cli.js` (parent) and
/// `node .../bin/claude` (basename) without flagging `node ./app.js` run from
/// a directory that merely happens to be called `claude`.
fn path_matches_agent(token: &str, registry: &[RegistryAgent]) -> Option<AgentRef> {
    let normalized = normalize_path(token);
    let base = script_basename(&normalized);
    let parent = parent_segment(&normalized);
    for agent in registry.iter().filter(|agent| agent.enabled) {
        for name in agent_names(agent) {
            let name = normalize_path(&name);
            if name.is_empty() {
                continue;
            }
            let name_base = name.rsplit('/').next().unwrap_or(&name);
            if base == name_base {
                return Some(agent.agent_ref());
            }
            if parent.as_deref() == Some(name_base) {
                return Some(agent.agent_ref());
            }
            if name.contains('/')
                && (normalized.ends_with(&format!("/{name}"))
                    || normalized.contains(&format!("/{name}/")))
            {
                return Some(agent.agent_ref());
            }
        }
    }
    None
}

fn agent_names(agent: &RegistryAgent) -> Vec<String> {
    let mut names = vec![agent.definition.bin.clone()];
    names.extend(agent.definition.aliases.iter().cloned());
    names
}

fn is_path_like(token: &str) -> bool {
    token.contains('/') || token.contains('\\')
}

fn normalize_path(value: &str) -> String {
    value
        .trim()
        .trim_matches(|ch| ch == '"' || ch == '\'')
        .replace('\\', "/")
        .to_ascii_lowercase()
}

fn last_segment(value: &str) -> &str {
    value
        .trim_matches(|ch| ch == '"' || ch == '\'')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(value)
}

fn parent_segment(path: &str) -> Option<String> {
    let mut segments = path.rsplit('/').filter(|segment| !segment.is_empty());
    segments.next()?;
    segments.next().map(str::to_string)
}

/// Lower-case basename with script and executable extensions removed.
fn script_basename(token: &str) -> String {
    let base = last_segment(token).to_ascii_lowercase();
    for extension in SCRIPT_EXTENSIONS {
        if let Some(stripped) = base.strip_suffix(extension) {
            return stripped.to_string();
        }
    }
    base
}

/// Lower-case executable name without the Windows extension.
fn process_name(name: &str) -> String {
    let base = last_segment(name).to_ascii_lowercase();
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(&base)
        .to_string()
}

/// Split a Windows command line. Unlike shell tokenization, backslashes are
/// literal path separators, not escapes.
fn tokenize_command_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            ch if ch.is_whitespace() && !quoted => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            ch => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started && !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::{AgentDefinition, resolve_registry};

    fn entry(pid: u32, parent: u32, name: &str, command: Option<&str>) -> ProcessEntry {
        ProcessEntry {
            pid,
            parent,
            name: name.to_string(),
            command: command.map(str::to_string),
        }
    }

    fn registry() -> Vec<RegistryAgent> {
        let custom = AgentDefinition::new("scope-agent", "Scope Agent", "scope-agent")
            .with_aliases(&["@scope/agent", "agent"]);
        resolve_registry(&[custom], &[])
    }

    fn shell() -> ProcessEntry {
        entry(100, 1, "powershell.exe", None)
    }

    #[test]
    fn direct_executable_wins_without_a_command_line() {
        let processes = vec![
            shell(),
            entry(200, 100, "claude.exe", None),
            entry(300, 200, "ping.exe", None),
        ];
        let found = identify_agent(100, &processes, &registry()).expect("agent");
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.pid, 200);
        assert_eq!(found.kind, ProcessMatchKind::Direct);
    }

    #[test]
    fn node_wrapper_matches_the_installed_package_path() {
        let processes = vec![
            shell(),
            entry(
                200,
                100,
                "node.exe",
                Some(
                    r#""C:\Program Files\nodejs\node.exe" "C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js" --flag"#,
                ),
            ),
        ];
        let found = identify_agent(100, &processes, &registry()).expect("agent");
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.kind, ProcessMatchKind::Wrapper);
    }

    #[test]
    fn node_wrapper_ignores_unrelated_scripts() {
        let processes = vec![
            shell(),
            entry(
                200,
                100,
                "node.exe",
                Some(r#"node C:\Users\claude\project\app.js"#),
            ),
        ];
        assert!(identify_agent(100, &processes, &registry()).is_none());
    }

    #[test]
    fn cmd_shim_matches_through_its_command() {
        let processes = vec![
            shell(),
            entry(
                200,
                100,
                "cmd.exe",
                Some(
                    r#"C:\WINDOWS\system32\cmd.exe /d /s /c "claude --dangerously-skip-permissions""#,
                ),
            ),
        ];
        let found = identify_agent(100, &processes, &registry()).expect("agent");
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.kind, ProcessMatchKind::Wrapper);
    }

    #[test]
    fn echo_claude_is_not_an_agent() {
        let processes = vec![
            shell(),
            entry(200, 100, "cmd.exe", Some(r"cmd.exe /c echo claude")),
        ];
        assert!(identify_agent(100, &processes, &registry()).is_none());
    }

    #[test]
    fn posix_shell_wrapper_matches_the_agent_command() {
        let processes = vec![
            shell(),
            entry(
                200,
                100,
                "bash.exe",
                Some(r#"bash -lc "scope-agent --resume""#),
            ),
        ];
        let found = identify_agent(100, &processes, &registry()).expect("agent");
        assert_eq!(found.agent.id, "scope-agent");
        assert_eq!(found.kind, ProcessMatchKind::Wrapper);
    }

    #[test]
    fn deepest_match_wins_over_the_shell_that_started_it() {
        let processes = vec![
            shell(),
            entry(200, 100, "bash.exe", Some(r"bash -lc claude")),
            entry(300, 200, "claude.exe", None),
        ];
        let found = identify_agent(100, &processes, &registry()).expect("agent");
        assert_eq!(found.pid, 300);
        assert_eq!(found.kind, ProcessMatchKind::Direct);
    }

    #[test]
    fn the_shell_root_can_be_the_agent_itself() {
        let processes = vec![entry(100, 1, "claude.exe", None)];
        let found = identify_agent(100, &processes, &registry()).expect("agent");
        assert_eq!(found.pid, 100);
        assert_eq!(found.kind, ProcessMatchKind::Direct);
    }

    #[test]
    fn processes_outside_the_shell_tree_are_ignored() {
        let processes = vec![
            shell(),
            entry(900, 1, "claude.exe", None),
            entry(200, 100, "cmd.exe", None),
        ];
        assert!(identify_agent(100, &processes, &registry()).is_none());
    }

    #[test]
    fn descendants_stop_at_the_root_and_survive_cycles() {
        let processes = vec![
            shell(),
            entry(200, 100, "a.exe", None),
            entry(300, 200, "b.exe", None),
            entry(100, 300, "loop.exe", None),
        ];
        let mut found = descendant_pids(100, &processes);
        found.sort_unstable();
        assert_eq!(found, vec![200, 300]);
    }

    #[test]
    fn only_script_and_shell_hosts_need_a_command_line() {
        assert!(needs_command_line("node.exe"));
        assert!(needs_command_line("C:\\Program Files\\Git\\bin\\bash.exe"));
        assert!(!needs_command_line("claude.exe"));
        assert!(!needs_command_line("ping.exe"));
    }
}
