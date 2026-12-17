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

/// Shell probe for a remote pane. `$$` names the exec shell; its parent is the
/// connection's sshd, which also parents the interactive shell, so the
/// descendants of that root are exactly this pane's processes. `ps` is tried in
/// procps, BSD and BusyBox forms.
///
/// The first two forms add the process-group columns (`pgid,sid,tpgid,tty`)
/// used to find the shell the user is actually typing into behind a login
/// wrapper; hosts whose `ps` rejects those columns fall back to the plain
/// `pid,ppid,args` shape and keep the older tree-based selection. `sess` is the
/// BSD spelling of `sid`.
///
/// The probe body runs under `sh -c` so it does not depend on the login
/// shell's syntax: fish has no `$$` and is common as an SSH login shell.
/// `sh` is present on any host that runs a POSIX agent CLI; the extra process
/// level is handled by walking up to the sshd root in
/// [`identify_agent_from_ps`].
///
/// Every form asks for wide output: an exec channel has no TTY, so both procps
/// and BusyBox otherwise trim the `args` column to 80 columns and cut an agent
/// script path in half (`node …/node_modules/@anthropic-ai/claude-code/cli.js`
/// does not fit). `-ww` is unlimited for procps/BSD, `-w` is the BusyBox and
/// procps wide flag, and the last forms keep working on `ps` implementations
/// that reject `-w`. The fourth form is the BusyBox-compatible one; the fifth
/// relies on BusyBox listing every process by default. `-e` is deliberately
/// not used: on BusyBox it means "show environment", which would append
/// `KEY=value` tokens to the command line.
///
/// `lstart` is placed before the command columns so anchored probes can match
/// the shell PID and its start time in the same snapshot. If a host rejects
/// `lstart`, a final legacy form still supports unanchored observation, while
/// anchored probes fail closed because the start identity is absent.
pub const PS_COMMAND: &str = "sh -c 'echo $$; \
LC_ALL=C ps -ww -axo pid,ppid,pgid,sid,tpgid,tty,lstart,args 2>/dev/null || \
LC_ALL=C ps -ww -axo pid,ppid,pgid,sess,tpgid,tty,lstart,command 2>/dev/null || \
LC_ALL=C ps -ww -axo pid,ppid,lstart,args 2>/dev/null || \
LC_ALL=C ps -w -A -o pid,ppid,lstart,args 2>/dev/null || \
LC_ALL=C ps -w -o pid,ppid,lstart,args 2>/dev/null || \
LC_ALL=C ps -A -o pid,ppid,lstart,args 2>/dev/null || \
ps -ww -axo pid,ppid,pgid,sid,tpgid,tty,args 2>/dev/null || \
ps -ww -axo pid,ppid,args 2>/dev/null || \
ps -w -A -o pid,ppid,args 2>/dev/null || ps -w -o pid,ppid,args 2>/dev/null || \
ps -A -o pid,ppid,args 2>/dev/null'";

/// Result of reading a remote process snapshot. `Unavailable` must not clear an
/// existing badge: a missing or unparsable `ps` says nothing about the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessProbe {
    Snapshot(Option<ProcessMatch>),
    Unavailable,
}

/// A successful remote process read used by both agent attribution and the
/// close-tab guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessObservation {
    pub agent: Option<ProcessMatch>,
    /// Processes below the pane's interactive shell. The SSH exec used to take
    /// the snapshot is a sibling of that shell, not one of these processes.
    /// `None` when multiple session-like children make the interactive branch
    /// ambiguous; agent attribution still works from the same snapshot.
    pub running_processes: Option<usize>,
    /// The pane's interactive shell in this snapshot, when it could be
    /// identified. The remote cwd probe reads this PID's `/proc/<pid>/cwd` so
    /// a restored pane can start in the directory the user left.
    pub shell_pid: Option<u32>,
    /// Stable identity of the interactive shell in this same snapshot.
    pub shell_identity: Option<ShellObservation>,
    /// Stable shell to promote as the pane anchor when none is known yet.
    /// Unlike [`Self::shell_identity`] (the foreground interactive shell), a
    /// one-shot login snapshot must not anchor on a transient startup or
    /// foreground subshell: this is the connection branch's own shell or the
    /// outermost login shell below a non-shell wrapper.
    pub anchor_identity: Option<ShellObservation>,
}

/// Interactive shell identity captured from one process snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellObservation {
    pub pid: u32,
    /// Executable name without a path or login-shell dash, e.g. `bash`.
    pub name: String,
    pub started_at: String,
    pub session: u32,
    pub tty: String,
}

/// One process from a platform snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent: u32,
    /// Stable process start identity from the same snapshot row as `pid`.
    pub started_at: Option<String>,
    /// Executable file name, e.g. `node.exe`.
    pub name: String,
    /// Full command line when the platform could read it.
    pub command: Option<String>,
    /// Process-group and terminal facts. `None` on platforms and `ps`
    /// fallbacks that do not expose them.
    pub terminal: Option<ProcessTerminal>,
}

/// Process-group and terminal facts for one snapshot row. Remote `ps` formats
/// that support `pgid`/`sid`/`tpgid`/`tty` fill this in; the pane's interactive
/// shell is otherwise indistinguishable from a login wrapper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessTerminal {
    /// Process group (`PGID`).
    pub process_group: u32,
    /// Session id (`SID`).
    pub session: u32,
    /// Foreground process group of the controlling terminal. `None` when the
    /// row has no terminal or `ps` reported `-1`.
    pub foreground_group: Option<u32>,
    /// Controlling terminal name (`pts/1`, `tty1`, `ttys000`), or `?`.
    pub tty: String,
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
    pub started_at: Option<String>,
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
                    started_at: entry.started_at.clone(),
                    name: entry.name.clone(),
                    kind,
                },
            ));
        }
    }
    best.map(|(_, _, found)| found)
}

/// Attribute an agent from the output of [`PS_COMMAND`].
///
/// The snapshot is anchored at the connection's sshd, so a stale agent under a
/// different login session cannot leak in. The probe may run through one or
/// more wrapper shells (`sh -c` inside fish/bash, an exec-optimized login
/// shell); walk up from the reported shell until an ancestor owns a sibling
/// interactive shell. Anything unexpected (no `ps` output, a missing shell or
/// parent, no sibling session) is `Unavailable` rather than "no agent", which
/// keeps a remote probe failure from clearing a badge.
pub fn identify_agent_from_ps(output: &str, registry: &[RegistryAgent]) -> ProcessProbe {
    let Some((shell_pid, processes)) = parse_probe(output) else {
        return ProcessProbe::Unavailable;
    };
    if processes.is_empty() || !processes.iter().any(|entry| entry.pid == shell_pid) {
        return ProcessProbe::Unavailable;
    }
    let Some((root, _)) = probe_root(shell_pid, &processes) else {
        return ProcessProbe::Unavailable;
    };
    ProcessProbe::Snapshot(identify_agent(root, &processes, registry))
}

/// Read both the attributed agent and the interactive shell's live subtree.
///
/// `None` has the same meaning as [`ProcessProbe::Unavailable`]: a failed or
/// untrustworthy snapshot must not make a running remote script look idle.
pub fn observe_processes_from_ps(
    output: &str,
    registry: &[RegistryAgent],
) -> Option<ProcessObservation> {
    let (shell_pid, processes) = parse_probe(output)?;
    if processes.is_empty() || !processes.iter().any(|entry| entry.pid == shell_pid) {
        return None;
    }
    let (root, probe_branch) = probe_root(shell_pid, &processes)?;
    let interactive_shell = interactive_shell_pid(root, probe_branch, &processes);
    let running_processes = if let Some(shell_pid) = interactive_shell {
        Some(descendant_pids(shell_pid, &processes).len())
    } else {
        // A login program such as tmux is not a shell, but it is still the
        // pane's interactive session. Only use it when it is the sole sibling;
        // with multiple exec/SFTP children there is no safe process to choose.
        let mut candidates = processes
            .iter()
            .filter(|entry| entry.parent == root && entry.pid != probe_branch)
            .map(|entry| entry.pid);
        match (candidates.next(), candidates.next()) {
            (Some(session_pid), None) => Some(descendant_pids(session_pid, &processes).len()),
            _ => None,
        }
    };
    Some(ProcessObservation {
        agent: identify_agent(root, &processes, registry),
        running_processes,
        shell_pid: interactive_shell,
        shell_identity: interactive_shell.and_then(|pid| shell_observation(pid, &processes)),
        anchor_identity: None,
    })
}

/// Read agent, process-count and shell observations from a connection-level
/// snapshot when this connection has exactly one interactive terminal branch.
///
/// This is the fallback for a pane whose per-shell PID anchor could not be
/// established (a gateway or login wrapper ignored the PTY+exec anchor). On a
/// transport that serves a single pane, the connection's sshd root identifies
/// that pane's subtree just as it did before connection pooling, so the badge
/// can still be tracked without an anchor. Snapshot delivery must run on the
/// pane's own transport; a snapshot with zero or several terminal branches is
/// ambiguous and returns `None` so no other pane's agent is attributed here.
pub fn observe_processes_for_single_shell_from_ps(
    output: &str,
    registry: &[RegistryAgent],
) -> Option<ProcessObservation> {
    let (processes, branch, interactive_shell, stable_shell) = single_branch_pane_ps(output)?;
    let running_processes = Some(match interactive_shell {
        Some(shell) => descendant_pids(shell, &processes).len(),
        None => descendant_pids(branch, &processes).len(),
    });
    Some(ProcessObservation {
        agent: identify_agent(branch, &processes, registry),
        running_processes,
        shell_pid: interactive_shell,
        shell_identity: interactive_shell.and_then(|pid| shell_observation(pid, &processes)),
        anchor_identity: stable_shell.and_then(|pid| shell_observation(pid, &processes)),
    })
}

/// Attribute an agent using a pane-owned shell PID captured when the shell was
/// opened. Shared SSH connections have several login shells below one sshd, so
/// walking to the connection root would mix panes.
pub fn identify_agent_for_anchor_from_ps(
    output: &str,
    anchor_pid: u32,
    started_at: &str,
    session: u32,
    tty: &str,
    registry: &[RegistryAgent],
) -> ProcessProbe {
    let Some((_, processes)) = anchored_processes(output, anchor_pid, started_at, session, tty)
    else {
        return ProcessProbe::Unavailable;
    };
    ProcessProbe::Snapshot(identify_agent(anchor_pid, &processes, registry))
}

/// Read the agent, live process count and interactive-shell cwd for one
/// anchored pane. A missing or non-shell anchor is unavailable rather than
/// evidence that the pane is idle.
pub fn observe_processes_for_anchor_from_ps(
    output: &str,
    anchor_pid: u32,
    started_at: &str,
    session: u32,
    tty: &str,
    registry: &[RegistryAgent],
) -> Option<ProcessObservation> {
    let (_, processes) = anchored_processes(output, anchor_pid, started_at, session, tty)?;
    let interactive_shell = interactive_shell_for_anchor(anchor_pid, &processes)?;
    let shell_identity = shell_observation(interactive_shell, &processes)?;
    Some(ProcessObservation {
        agent: identify_agent(anchor_pid, &processes, registry),
        running_processes: Some(descendant_pids(interactive_shell, &processes).len()),
        shell_pid: Some(interactive_shell),
        shell_identity: Some(shell_identity),
        anchor_identity: None,
    })
}

/// Discover a newly opened pane shell by comparing two remote process
/// snapshots taken immediately before and after opening a plain shell channel.
///
/// Some gateways and login wrappers treat every PTY channel as an interactive
/// login and ignore an exec command on that channel, so the PTY+exec anchor
/// bootstrap never runs. A no-PTY exec probe still works on those hosts. The
/// new shell is the single terminal-bearing branch that appeared below the
/// same SSH connection root between the two snapshots.
///
/// Returns `None` when the new branch is absent, ambiguous, or cannot be
/// identified without guessing. A subshell or foreground command inside an
/// already-known branch is deliberately not treated as a new pane.
pub fn discover_new_shell_from_ps(before: &str, after: &str) -> Option<ShellObservation> {
    let (_, before_processes) = parse_probe(before)?;
    let (after_probe_pid, after_processes) = parse_probe(after)?;
    if after_processes.is_empty()
        || !after_processes
            .iter()
            .any(|entry| entry.pid == after_probe_pid)
    {
        return None;
    }
    let (root, probe_branch) = probe_root(after_probe_pid, &after_processes)?;
    let mut new_branches = terminal_shell_branches(root, probe_branch, &after_processes)
        .into_iter()
        .filter(|pid| {
            let Some(branch) = after_processes.iter().find(|entry| entry.pid == *pid) else {
                return false;
            };
            !before_processes
                .iter()
                .any(|old| same_process_identity(old, branch))
        });
    let branch = new_branches.next()?;
    if new_branches.next().is_some() {
        return None;
    }
    let interactive = interactive_shell_pid(branch, 0, &after_processes).unwrap_or(branch);
    shell_observation(interactive, &after_processes)
}

/// PID selected for cwd lookup when the caller already knows the pane anchor.
pub fn interactive_shell_pid_for_anchor_from_ps(
    output: &str,
    anchor_pid: u32,
    started_at: &str,
    session: u32,
    tty: &str,
) -> Option<u32> {
    let (_, processes) = anchored_processes(output, anchor_pid, started_at, session, tty)?;
    interactive_shell_for_anchor(anchor_pid, &processes)
}

pub fn interactive_shell_for_anchor_from_ps(
    output: &str,
    anchor_pid: u32,
    started_at: &str,
    session: u32,
    tty: &str,
) -> Option<ShellObservation> {
    let (_, processes) = anchored_processes(output, anchor_pid, started_at, session, tty)?;
    let interactive_shell = interactive_shell_for_anchor(anchor_pid, &processes)?;
    shell_observation(interactive_shell, &processes)
}

/// Complete direct-child branches below `root` that own a terminal and contain
/// at least one shell. Exec/SFTP probe branches have no terminal and are
/// excluded; `probe_branch` is also excluded explicitly so its descendants can
/// never be mistaken for a pane.
fn terminal_shell_branches(root: u32, probe_branch: u32, processes: &[ProcessEntry]) -> Vec<u32> {
    let probe_descendants: HashSet<u32> = descendant_pids(probe_branch, processes)
        .into_iter()
        .chain([probe_branch])
        .collect();
    let shell_pids: HashSet<u32> = processes
        .iter()
        .filter(|entry| is_shell_process(entry))
        .map(|entry| entry.pid)
        .collect();
    let has_terminal_columns = processes.iter().any(|entry| entry.terminal.is_some());

    let mut branches = Vec::new();
    for entry in processes.iter().filter(|entry| {
        entry.parent == root && entry.pid != probe_branch && !probe_descendants.contains(&entry.pid)
    }) {
        if has_terminal_columns
            && !entry
                .terminal
                .as_ref()
                .is_some_and(|terminal| !terminal.tty.is_empty() && terminal.tty != "?")
        {
            continue;
        }
        let mut branch_pids = descendant_pids(entry.pid, processes);
        branch_pids.push(entry.pid);
        if branch_pids.iter().any(|pid| shell_pids.contains(&pid)) {
            branches.push(entry.pid);
        }
    }
    branches
}

fn same_process_identity(left: &ProcessEntry, right: &ProcessEntry) -> bool {
    if left.pid != right.pid {
        return false;
    }
    match (&left.started_at, &right.started_at) {
        (Some(left), Some(right)) => left == right,
        // A legacy `ps` without `lstart` cannot distinguish PID reuse. Treat an
        // unchanged PID as pre-existing rather than claiming a guessed pane.
        _ => true,
    }
}

/// PID of the pane's interactive shell, read from the same snapshot as
/// [`identify_agent_from_ps`]. Used to ask the kernel for the shell's current
/// directory before a split or quick-open.
///
/// The login shell is usually a direct child of the connection's sshd, but a
/// login wrapper (`csh -c csh`, `ForceCommand`, a login script) can put the
/// real shell one level lower, so the selection is shared with the close guard
/// in [`interactive_shell_pid`] instead of picking the first direct shell.
pub fn interactive_shell_pid_from_ps(output: &str) -> Option<u32> {
    let (shell_pid, processes) = parse_probe(output)?;
    if !processes.iter().any(|entry| entry.pid == shell_pid) {
        return None;
    }
    let (root, probe_branch) = probe_root(shell_pid, &processes)?;
    interactive_shell_pid(root, probe_branch, &processes)
}

/// The one selection rule for the pane's interactive shell, shared by the cwd
/// probe and the close guard.
///
/// That shell is the shell the user is typing into, which is not always a
/// direct child of the connection's sshd. When the snapshot exposes process
/// groups, take the terminal's foreground group, find the process that owns
/// it, and walk up through parents to the nearest shell on the same terminal
/// and session. A foreground command (`sleep`, a pipeline, an agent) therefore
/// still resolves to the shell that started it. When the foreground process
/// has exited, the columns are unavailable, or the pane cannot be identified,
/// fall back to the tree-shape rules.
fn interactive_shell_pid(root: u32, probe_branch: u32, processes: &[ProcessEntry]) -> Option<u32> {
    foreground_interactive_shell(root, probe_branch, processes)
        .or_else(|| legacy_interactive_shell(root, probe_branch, processes))
}

fn anchored_processes(
    output: &str,
    anchor_pid: u32,
    started_at: &str,
    session: u32,
    tty: &str,
) -> Option<(u32, Vec<ProcessEntry>)> {
    let (probe_pid, processes) = parse_probe(output)?;
    let anchor = processes.iter().find(|entry| entry.pid == anchor_pid)?;
    let terminal = anchor.terminal.as_ref();
    (is_shell_process(anchor)
        && anchor.started_at.as_deref() == Some(started_at)
        && terminal.is_some_and(|terminal| terminal.session == session && terminal.tty == tty))
    .then_some((probe_pid, processes))
}

fn interactive_shell_for_anchor(anchor_pid: u32, processes: &[ProcessEntry]) -> Option<u32> {
    let anchor = processes.iter().find(|entry| entry.pid == anchor_pid)?;
    if !is_shell_process(anchor) {
        return None;
    }
    // The probe shell belongs to another branch, so zero excludes nothing from
    // the anchored pane. A direct shell can itself be the answer when it has no
    // terminal child (the idle-prompt case).
    interactive_shell_pid(anchor_pid, 0, processes).or(Some(anchor_pid))
}

fn shell_observation(pid: u32, processes: &[ProcessEntry]) -> Option<ShellObservation> {
    let entry = processes.iter().find(|entry| entry.pid == pid)?;
    let terminal = entry.terminal.as_ref()?;
    let name = entry
        .name
        .rsplit('/')
        .next()
        .unwrap_or(&entry.name)
        .trim_start_matches('-')
        .to_string();
    Some(ShellObservation {
        pid,
        name,
        started_at: entry.started_at.clone()?,
        session: terminal.session,
        tty: terminal.tty.clone(),
    })
}

/// Select the shell from the terminal's foreground process group. `None` when
/// the extended columns are missing or the pane cannot be identified.
fn foreground_interactive_shell(
    root: u32,
    probe_branch: u32,
    processes: &[ProcessEntry],
) -> Option<u32> {
    let branch = terminal_branch(root, probe_branch, processes)?;
    let terminal = branch.terminal.as_ref()?;
    let foreground = terminal.foreground_group?;
    // Prefer the process whose pid is the foreground pgid (the group leader);
    // if it already exited, any member of that group still walks up to the
    // same shell.
    let mut current = processes
        .iter()
        .find(|entry| entry.pid == foreground)
        .or_else(|| {
            processes.iter().find(|entry| {
                entry
                    .terminal
                    .as_ref()
                    .is_some_and(|own| own.process_group == foreground)
            })
        })?;
    for _ in 0..=processes.len() {
        if current.pid == root {
            return None;
        }
        if is_shell_process(current)
            && let Some(own) = current.terminal.as_ref()
            && own.tty == terminal.tty
            && own.session == terminal.session
        {
            return Some(current.pid);
        }
        let parent = current.parent;
        current = processes.iter().find(|entry| entry.pid == parent)?;
    }
    None
}

/// The single direct child of the connection root that owns a terminal.
/// Exec/SFTP channels have `?` and are ignored; a second terminal branch makes
/// the pane ambiguous and yields `None` instead of a guess.
fn terminal_branch(
    root: u32,
    probe_branch: u32,
    processes: &[ProcessEntry],
) -> Option<&ProcessEntry> {
    let excluded: HashSet<u32> = descendant_pids(probe_branch, processes)
        .into_iter()
        .chain([probe_branch])
        .collect();
    let mut branches = processes.iter().filter(|entry| {
        entry.parent == root
            && !excluded.contains(&entry.pid)
            && entry
                .terminal
                .as_ref()
                .is_some_and(|terminal| !terminal.tty.is_empty() && terminal.tty != "?")
    });
    let branch = branches.next()?;
    branches.next().is_none().then_some(branch)
}

/// The pane's single interactive branch below `root`, or `None` when the
/// snapshot is ambiguous. Extended `ps` rows select one terminal-bearing
/// branch; legacy rows without terminal columns fall back to a single branch
/// that contains a shell.
fn unique_interactive_branch(
    root: u32,
    probe_branch: u32,
    processes: &[ProcessEntry],
) -> Option<u32> {
    let has_terminal_columns = processes.iter().any(|entry| entry.terminal.is_some());
    if has_terminal_columns {
        return terminal_branch(root, probe_branch, processes).map(|entry| entry.pid);
    }
    let mut branches = terminal_shell_branches(root, probe_branch, processes);
    match branches.as_slice() {
        [_] => branches.pop(),
        _ => None,
    }
}

/// Deepest shell below `branch`, including `branch` itself. Mirrors the
/// tree-shape fallback in [`legacy_interactive_shell`].
fn deepest_shell_in_branch(branch: u32, processes: &[ProcessEntry]) -> Option<u32> {
    let levels = depths(branch, processes);
    processes
        .iter()
        .filter(|entry| is_shell_process(entry))
        .filter_map(|entry| levels.get(&entry.pid).map(|depth| (*depth, entry.pid)))
        .max_by_key(|(depth, pid)| (*depth, *pid))
        .map(|(_, pid)| pid)
}

/// Parse one snapshot and return its processes, the single interactive branch,
/// the foreground interactive shell, and the stable branch shell used for
/// anchor promotion.
fn single_branch_pane_ps(
    output: &str,
) -> Option<(Vec<ProcessEntry>, u32, Option<u32>, Option<u32>)> {
    let (shell_pid, processes) = parse_probe(output)?;
    if processes.is_empty() || !processes.iter().any(|entry| entry.pid == shell_pid) {
        return None;
    }
    let (root, probe_branch) = probe_root(shell_pid, &processes)?;
    let branch = unique_interactive_branch(root, probe_branch, &processes)?;
    let mut branch_pids = descendant_pids(branch, &processes);
    branch_pids.push(branch);
    let interactive_shell = interactive_shell_for_anchor(branch, &processes)
        .or_else(|| {
            interactive_shell_pid(root, probe_branch, &processes)
                .filter(|pid| branch_pids.contains(pid))
        })
        .or_else(|| deepest_shell_in_branch(branch, &processes));
    let stable_shell = stable_shell_in_branch(branch, &processes);
    Some((processes, branch, interactive_shell, stable_shell))
}

/// The stable login shell of a connection branch. A transient startup or
/// foreground subshell must never become the anchor: use the branch process
/// itself when it is a shell (including `csh -c csh`), otherwise the
/// outermost shell below a non-shell login/wrapper program.
fn stable_shell_in_branch(branch: u32, processes: &[ProcessEntry]) -> Option<u32> {
    let entry = processes.iter().find(|entry| entry.pid == branch)?;
    if is_shell_process(entry) {
        return Some(branch);
    }
    let levels = depths(branch, processes);
    processes
        .iter()
        .filter(|entry| is_shell_process(entry))
        .filter_map(|entry| levels.get(&entry.pid).map(|depth| (*depth, entry.pid)))
        .min_by_key(|(depth, pid)| (*depth, *pid))
        .map(|(_, pid)| pid)
}

/// Tree-shape selection used when the foreground columns are unavailable.
///
/// Prefer a direct shell child of the root. Otherwise follow the single child
/// branch that contains a shell and take its deepest shell, which is the one
/// the user types into when a shell wrapper launches another shell. Multiple
/// shell branches remain ambiguous and return `None`; probing a guessed pane
/// would be worse than reporting an unavailable directory.
fn legacy_interactive_shell(
    root: u32,
    probe_branch: u32,
    processes: &[ProcessEntry],
) -> Option<u32> {
    if let Some(direct) = processes
        .iter()
        .find(|entry| entry.parent == root && entry.pid != probe_branch && is_shell_process(entry))
    {
        return Some(direct.pid);
    }

    // Exclude the probe process and anything it launched. Everything else
    // below the connection root belongs to the pane.
    let probe_descendants: HashSet<u32> = descendant_pids(probe_branch, processes)
        .into_iter()
        .chain([probe_branch])
        .collect();
    let shell_pids: HashSet<u32> = processes
        .iter()
        .filter(|entry| is_shell_process(entry))
        .map(|entry| entry.pid)
        .collect();
    let mut shell_branches = Vec::new();
    for branch in processes
        .iter()
        .filter(|entry| entry.parent == root && !probe_descendants.contains(&entry.pid))
    {
        let mut branch_processes = descendant_pids(branch.pid, processes);
        branch_processes.push(branch.pid);
        if branch_processes.iter().any(|pid| shell_pids.contains(pid)) {
            shell_branches.push(branch.pid);
        }
    }
    let [branch] = shell_branches.as_slice() else {
        return None;
    };

    // A wrapper can itself be a shell and launch the real interactive shell.
    // The deepest shell in the branch is the one the user is typing into.
    let depths = depths(*branch, processes);
    processes
        .iter()
        .filter(|entry| is_shell_process(entry))
        .filter_map(|entry| depths.get(&entry.pid).map(|depth| (*depth, entry.pid)))
        .max_by_key(|(depth, pid)| (*depth, *pid))
        .map(|(_, pid)| pid)
}

/// Split the probe output into the `echo $$` pid and the `ps` rows.
fn parse_probe(output: &str) -> Option<(u32, Vec<ProcessEntry>)> {
    let mut shell_pid = None;
    let mut processes = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if shell_pid.is_none() {
            // The `echo $$` line comes first; ignore any shell profile noise.
            if let Ok(pid) = line.parse::<u32>() {
                shell_pid = Some(pid);
            }
            continue;
        }
        let Some(entry) = parse_ps_line(line) else {
            continue;
        };
        processes.push(entry);
    }
    Some((shell_pid?, processes))
}

/// How many wrapper shells may sit between the probe and the connection's
/// sshd. A fish/bash login shell invoking `sh -c` adds one level; an
/// exec-optimized shell adds none.
const MAX_PROBE_DEPTH: usize = 4;

/// Walk up from the probe shell and return the first ancestor that has an
/// interactive shell as a child other than the branch the probe came from.
/// The second value is that probe branch, so callers can tell the interactive
/// sibling apart from a wrapper shell (`fish -c sh -c ...`) on the same branch.
fn probe_root(shell_pid: u32, processes: &[ProcessEntry]) -> Option<(u32, u32)> {
    let mut child = shell_pid;
    for _ in 0..MAX_PROBE_DEPTH {
        let entry = processes.iter().find(|entry| entry.pid == child)?;
        let parent = entry.parent;
        if parent == 0 {
            return None;
        }
        let parent_entry = processes.iter().find(|entry| entry.pid == parent)?;
        let other_children = processes
            .iter()
            .any(|entry| entry.parent == parent && entry.pid != child);
        // The nearest sshd-named ancestor is this connection's root. Never
        // climb past it to a listener/master: a container commonly runs
        // `sshd -D` as PID 1, and the listener's other children belong to
        // other sessions, so attributing one of their agents here would be
        // wrong. Requiring another child keeps a truncated or exec-only
        // snapshot Unavailable.
        if is_sshd_process(parent_entry) {
            return other_children.then_some((parent, child));
        }
        // Fallback for renamed/containerised servers: the interactive shell
        // sibling identifies the root without relying on the sshd name.
        let has_interactive_sibling = processes
            .iter()
            .any(|entry| entry.parent == parent && entry.pid != child && is_shell_process(entry));
        if has_interactive_sibling {
            return Some((parent, child));
        }
        child = parent;
    }
    None
}

fn is_sshd_process(entry: &ProcessEntry) -> bool {
    let name = entry.name.to_ascii_lowercase();
    let name = name.trim_end_matches(':');
    name == "sshd" || name == "sshd-session" || name == "dropbear"
}

/// Shell executable names, including the BusyBox applets.
fn is_shell_name(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "ksh"
            | "ksh93"
            | "mksh"
            | "ash"
            | "hush"
            | "csh"
            | "tcsh"
            | "fish"
            | "yash"
    )
}

/// A shell executable, optionally invoked as a login shell (`-bash`,
/// `-fish`), or a BusyBox applet (`busybox sh`, the Alpine login shell). Used
/// only to recognise the interactive sibling of the probe.
fn is_shell_process(entry: &ProcessEntry) -> bool {
    let name = entry.name.trim_start_matches('-').to_ascii_lowercase();
    if is_shell_name(&name) {
        return true;
    }
    name == "busybox"
        && entry.command.as_deref().is_some_and(|command| {
            command
                .split_whitespace()
                .skip(1)
                .find(|token| !token.starts_with('-'))
                .is_some_and(|applet| is_shell_name(applet.trim_start_matches('-')))
        })
}

fn parse_ps_line(line: &str) -> Option<ProcessEntry> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let pid = fields.first()?.parse::<u32>().ok()?;
    let parent = fields.get(1)?.parse::<u32>().ok()?;
    if let Some((terminal, started_at, args)) = parse_extended_process_fields(&fields[2..]) {
        return Some(ProcessEntry {
            pid,
            parent,
            started_at,
            name: args
                .first()
                .map(|arg| last_segment(arg).to_string())
                .unwrap_or_default(),
            command: (!args.is_empty()).then(|| args.join(" ")),
            terminal: Some(terminal),
        });
    }
    let (started_at, args) = parse_legacy_process_fields(&fields[2..]);
    Some(ProcessEntry {
        pid,
        parent,
        started_at,
        name: args
            .first()
            .map(|arg| last_segment(arg).to_string())
            .unwrap_or_default(),
        command: (!args.is_empty()).then(|| args.join(" ")),
        terminal: None,
    })
}

/// Split `pgid sid tpgid tty lstart args…` from an extended row. The terminal
/// token is the discriminator: a legacy row puts the executable there, and no
/// executable name looks like a terminal.
fn parse_extended_process_fields<'a>(
    fields: &'a [&'a str],
) -> Option<(ProcessTerminal, Option<String>, &'a [&'a str])> {
    let process_group = fields.first()?.parse::<u32>().ok()?;
    let session = fields.get(1)?.parse::<u32>().ok()?;
    let foreground = fields.get(2)?.parse::<i64>().ok()?;
    let tty = *fields.get(3)?;
    if !looks_like_tty(tty) {
        return None;
    }
    let rest = &fields[4..];
    let (started_at, args) = parse_process_start(rest);
    Some((
        ProcessTerminal {
            process_group,
            session,
            foreground_group: u32::try_from(foreground).ok().filter(|pgid| *pgid > 0),
            tty: tty.to_string(),
        },
        started_at,
        args,
    ))
}

fn parse_legacy_process_fields<'a>(fields: &'a [&'a str]) -> (Option<String>, &'a [&'a str]) {
    parse_process_start(fields)
}

fn parse_process_start<'a>(fields: &'a [&'a str]) -> (Option<String>, &'a [&'a str]) {
    const START_FIELDS: usize = 5;
    if fields.len() > START_FIELDS && looks_like_process_start(&fields[..START_FIELDS]) {
        (
            Some(fields[..START_FIELDS].join(" ")),
            &fields[START_FIELDS..],
        )
    } else {
        (None, fields)
    }
}

fn looks_like_process_start(fields: &[&str]) -> bool {
    let [weekday, month, day, time, year] = fields else {
        return false;
    };
    matches!(
        *weekday,
        "Sun" | "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat"
    ) && matches!(
        *month,
        "Jan"
            | "Feb"
            | "Mar"
            | "Apr"
            | "May"
            | "Jun"
            | "Jul"
            | "Aug"
            | "Sep"
            | "Oct"
            | "Nov"
            | "Dec"
    ) && day.parse::<u8>().is_ok_and(|day| (1..=31).contains(&day))
        && looks_like_clock_time(time)
        && year.len() == 4
        && year.bytes().all(|byte| byte.is_ascii_digit())
}

fn looks_like_clock_time(value: &str) -> bool {
    let mut parts = value.split(':');
    let [Some(hour), Some(minute), Some(second), None] =
        [parts.next(), parts.next(), parts.next(), parts.next()]
    else {
        return false;
    };
    hour.len() == 2
        && minute.len() == 2
        && second.len() == 2
        && hour.bytes().all(|byte| byte.is_ascii_digit())
        && minute.bytes().all(|byte| byte.is_ascii_digit())
        && second.bytes().all(|byte| byte.is_ascii_digit())
}

/// Terminal names printed by procps (`pts/1`, `tty1`, `?`), BSD
/// (`ttys000`, `console`, `?`) and `/dev/…` forms.
fn looks_like_tty(token: &str) -> bool {
    token == "?"
        || token == "console"
        || token.starts_with("tty")
        || token.starts_with("pts/")
        || token.starts_with("/dev/")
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
        // Explicit package fragments (for example
        // `@earendil-works/pi-coding-agent`) match anywhere in the script
        // path, which covers npm layouts whose entry point is a generic
        // `dist/bundle/cli.js`.
        for package in &agent.definition.packages {
            let package = normalize_path(package);
            if !package.is_empty() && normalized.contains(&package) {
                return Some(agent.agent_ref());
            }
        }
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
            started_at: None,
            name: name.to_string(),
            command: command.map(str::to_string),
            terminal: None,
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

    /// Pi ships as an npm package whose entry point is a generic
    /// `dist/bundle/cli.js`; the package directory is the only stable marker.
    #[test]
    fn node_wrapper_matches_the_pi_package_entry_point() {
        let processes = vec![
            shell(),
            entry(
                200,
                100,
                "node.exe",
                Some(
                    r#""C:\Program Files\nodejs\node.exe" "C:\Users\me\AppData\Roaming\npm\node_modules\@earendil-works\pi-coding-agent\dist\bundle\cli.js""#,
                ),
            ),
        ];
        let found = identify_agent(100, &processes, &registry()).expect("agent");
        assert_eq!(found.agent.id, "pi");
        assert_eq!(found.kind, ProcessMatchKind::Wrapper);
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

    const REMOTE_HEADER: &str = "    PID    PPID COMMAND";

    #[test]
    fn remote_ps_snapshot_finds_the_agent_under_the_interactive_shell() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             1 0 /sbin/init\n\
             900 700 sshd: me@pts/0\n\
             901 900 -bash\n\
             910 900 bash -c echo $$; ps -eo pid,ppid,args\n\
             920 910 ps -eo pid,ppid,args\n\
             930 901 node /home/me/lib/node_modules/@anthropic-ai/claude-code/cli.js\n"
        );
        let probe = identify_agent_from_ps(&output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected a snapshot with an agent, got {probe:?}");
        };
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.pid, 930);
        assert_eq!(found.kind, ProcessMatchKind::Wrapper);
    }

    #[test]
    fn remote_ps_snapshot_finds_a_direct_agent_binary() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/1\n\
             901 900 -zsh\n\
             910 900 sh -c echo $$; ps\n\
             930 901 /usr/local/bin/claude\n"
        );
        let process_entries = parse_remote(&output);
        assert_eq!(process_entries.len(), 4);
        let probe = identify_agent_from_ps(&output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected an agent, got {probe:?}");
        };
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.kind, ProcessMatchKind::Direct);
    }

    #[test]
    fn remote_observation_counts_the_interactive_shell_descendants() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/1\n\
             901 900 -zsh\n\
             910 900 sh -c echo $$; ps\n\
             920 910 ps -eo pid,ppid,args\n\
             930 901 node /home/me/lib/node_modules/@anthropic-ai/claude-code/cli.js\n"
        );
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(observation.running_processes, Some(1));
        assert_eq!(
            observation.agent.expect("agent").agent.id,
            "claude",
            "the same snapshot must feed both attribution and close guards"
        );
    }

    #[test]
    fn remote_observation_reports_an_idle_shell() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/1\n\
             901 900 -zsh\n\
             910 900 sh -c echo $$; ps\n\
             920 910 ps -eo pid,ppid,args\n"
        );
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(observation.running_processes, Some(0));
        assert_eq!(
            observation.shell_pid,
            Some(901),
            "the snapshot names the shell whose cwd the remote probe reads"
        );
        assert!(observation.agent.is_none());
    }

    #[test]
    fn single_shell_fallback_attributes_an_agent_without_an_anchor() {
        const START: &str = "Sun Dec 14 14:02:17 2026";
        let output = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: me@pts/1\n\
             901 900 901 901 901 pts/1 {START} -bash\n\
             930 901 /usr/local/bin/claude\n\
             990 900 990 900 -1 ? sh -c echo $$; ps\n"
        );
        let observation = observe_processes_for_single_shell_from_ps(&output, &registry())
            .expect("single shell connection snapshot");
        let agent = observation.agent.expect("agent");
        assert_eq!(agent.agent.id, "claude");
        assert_eq!(agent.pid, 930);
        assert_eq!(observation.running_processes, Some(1));
        assert_eq!(observation.shell_pid, Some(901));
        let identity = observation.shell_identity.expect("shell identity");
        assert_eq!(identity.pid, 901);
        assert_eq!(identity.tty, "pts/1");
    }

    #[test]
    fn single_shell_anchor_identity_prefers_the_login_branch_over_a_foreground_subshell() {
        const START: &str = "Sun Dec 14 14:02:17 2026";
        let output = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: me@pts/1\n\
             901 900 901 901 905 pts/1 {START} -bash\n\
             905 901 905 901 905 pts/1 {START} bash --noprofile\n\
             930 905 /usr/local/bin/claude\n\
             990 900 990 900 -1 ? sh -c echo $$; ps\n"
        );
        let observation = observe_processes_for_single_shell_from_ps(&output, &registry())
            .expect("single shell connection snapshot");
        assert_eq!(
            observation
                .anchor_identity
                .expect("stable anchor identity")
                .pid,
            901,
            "anchor promotion must stay on the login branch shell"
        );
        assert_eq!(
            observation
                .shell_identity
                .expect("foreground shell identity")
                .pid,
            905,
            "interactive shell/cwd observation still follows the foreground shell"
        );
    }

    #[test]
    fn single_shell_fallback_rejects_two_terminal_branches_on_one_connection() {
        const START: &str = "Sun Dec 14 14:02:17 2026";
        let output = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: me@notty\n\
             901 900 901 901 901 pts/1 {START} -bash\n\
             930 901 /usr/local/bin/claude\n\
             902 900 902 902 902 pts/2 {START} -zsh\n\
             940 902 /usr/local/bin/codex\n\
             990 900 990 900 -1 ? sh -c echo $$; ps\n"
        );
        assert!(
            observe_processes_for_single_shell_from_ps(&output, &registry()).is_none(),
            "a shared connection must not attribute either pane's agent"
        );
    }

    #[test]
    fn single_shell_fallback_works_with_legacy_ps_without_terminal_columns() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/0\n\
             901 900 -ash\n\
             910 900 sh -c echo $$; ps\n\
             930 901 /usr/local/bin/claude\n"
        );
        let observation = observe_processes_for_single_shell_from_ps(&output, &registry())
            .expect("legacy single shell snapshot");
        assert_eq!(observation.agent.expect("agent").agent.id, "claude");
        assert_eq!(observation.shell_pid, Some(901));
        assert!(
            observation.shell_identity.is_none(),
            "a legacy ps row has no identity to anchor future probes"
        );
    }

    #[test]
    fn remote_observation_handles_a_non_shell_interactive_session() {
        let output = format!(
            "911\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/3\n\
             901 900 tmux new -A -s main\n\
             910 900 fish -c sh -c 'echo $$; ps'\n\
             911 910 sh -c echo $$; ps\n\
             920 911 ps -eo pid,ppid,args\n\
             930 901 claude\n"
        );
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(observation.running_processes, Some(1));
        assert_eq!(
            observation.agent.expect("agent").agent.id,
            "claude",
            "an unreadable process count must not drop agent attribution"
        );
    }

    #[test]
    fn anchored_observations_do_not_mix_two_panes_on_one_connection() {
        const FIRST_START: &str = "Sun Dec 14 14:02:17 2026";
        const SECOND_START: &str = "Sun Dec 14 14:02:18 2026";
        let output = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 sshd: me@notty\n\
             901 900 901 901 901 pts/1 {FIRST_START} -bash\n\
             930 901 /usr/local/bin/claude\n\
             902 900 902 902 902 pts/2 {SECOND_START} -zsh\n\
             940 902 /usr/local/bin/codex\n\
             990 900 sh -c echo $$; ps\n"
        );
        let first = observe_processes_for_anchor_from_ps(
            &output,
            901,
            FIRST_START,
            901,
            "pts/1",
            &registry(),
        )
        .expect("first pane");
        let second = observe_processes_for_anchor_from_ps(
            &output,
            902,
            SECOND_START,
            902,
            "pts/2",
            &registry(),
        )
        .expect("second pane");

        assert_eq!(
            first.agent.as_ref().map(|found| found.agent.id.as_str()),
            Some("claude")
        );
        assert_eq!(
            second.agent.as_ref().map(|found| found.agent.id.as_str()),
            Some("codex")
        );
        assert_eq!(first.running_processes, Some(1));
        assert_eq!(second.running_processes, Some(1));
        assert_eq!(first.shell_pid, Some(901));
        assert_eq!(second.shell_pid, Some(902));
        assert_eq!(
            first
                .shell_identity
                .as_ref()
                .map(|shell| shell.tty.as_str()),
            Some("pts/1")
        );
        assert_eq!(
            interactive_shell_pid_for_anchor_from_ps(&output, 901, FIRST_START, 901, "pts/1"),
            Some(901)
        );
        assert_eq!(
            interactive_shell_pid_for_anchor_from_ps(&output, 902, SECOND_START, 902, "pts/2"),
            Some(902)
        );
    }

    #[test]
    fn anchored_observations_require_a_live_shell_anchor() {
        const START: &str = "Sun Dec 14 14:02:17 2026";
        let output = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 sshd: me@notty\n\
             901 900 901 901 901 pts/1 {START} -bash\n\
             930 901 /usr/local/bin/claude\n\
             990 900 sh -c echo $$; ps\n"
        );
        assert_eq!(
            identify_agent_for_anchor_from_ps(&output, 999, START, 901, "pts/1", &registry()),
            ProcessProbe::Unavailable
        );
        assert_eq!(
            identify_agent_for_anchor_from_ps(
                &output,
                901,
                "Sun Dec 14 14:02:18 2026",
                901,
                "pts/1",
                &registry()
            ),
            ProcessProbe::Unavailable
        );
        assert_eq!(
            identify_agent_for_anchor_from_ps(&output, 901, START, 902, "pts/2", &registry()),
            ProcessProbe::Unavailable
        );
        assert!(
            observe_processes_for_anchor_from_ps(&output, 930, START, 901, "pts/1", &registry())
                .is_none()
        );
        assert!(
            interactive_shell_pid_for_anchor_from_ps(&output, 999, START, 901, "pts/1").is_none()
        );
    }

    #[test]
    fn snapshot_diff_discovers_a_new_csh_wrapper_shell() {
        const START: &str = "Tue Dec 15 14:30:01 2026";
        let before = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             990 900 990 900 -1 ? sh -c echo $$; ps\n"
        );
        let after = format!(
            "991\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             901 900 901 901 902 pts/1 {START} /usr/bin/csh -c csh\n\
             902 901 902 901 902 pts/1 {START} -sh\n\
             991 900 991 900 -1 ? sh -c echo $$; ps\n"
        );
        let found = discover_new_shell_from_ps(&before, &after).expect("new pane shell");
        assert_eq!(found.pid, 902);
        assert_eq!(found.name, "sh");
        assert_eq!(found.started_at, START);
        assert_eq!(found.session, 901);
        assert_eq!(found.tty, "pts/1");
    }

    #[test]
    fn snapshot_diff_ignores_existing_branches_and_picks_the_new_one() {
        const OLD: &str = "Tue Dec 15 14:30:01 2026";
        const NEW: &str = "Tue Dec 15 14:30:02 2026";
        let before = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             901 900 901 901 901 pts/1 {OLD} -bash\n\
             991 900 991 900 -1 ? sh -c echo $$; ps\n"
        );
        let after = format!(
            "992\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             901 900 901 901 901 pts/1 {OLD} -bash\n\
             903 900 903 903 904 pts/2 {NEW} /usr/bin/csh -c csh\n\
             904 903 904 903 904 pts/2 {NEW} -sh\n\
             992 900 992 900 -1 ? sh -c echo $$; ps\n"
        );
        let found = discover_new_shell_from_ps(&before, &after).expect("new pane shell");
        assert_eq!(found.pid, 904);
        assert_eq!(found.session, 903);
        assert_eq!(found.tty, "pts/2");
    }

    #[test]
    fn snapshot_diff_rejects_ambiguous_new_branches() {
        const START: &str = "Tue Dec 15 14:30:02 2026";
        let before = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             990 900 990 900 -1 ? sh -c echo $$; ps\n"
        );
        let after = format!(
            "992\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             901 900 901 901 901 pts/1 {START} -bash\n\
             902 900 902 902 902 pts/2 {START} -zsh\n\
             992 900 992 900 -1 ? sh -c echo $$; ps\n"
        );
        assert!(discover_new_shell_from_ps(&before, &after).is_none());
    }

    #[test]
    fn snapshot_diff_does_not_treat_a_subshell_in_an_existing_pane_as_new() {
        const START: &str = "Tue Dec 15 14:30:01 2026";
        let before = format!(
            "990\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             901 900 901 901 901 pts/1 {START} -bash\n\
             990 900 990 900 -1 ? sh -c echo $$; ps\n"
        );
        let after = format!(
            "991\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: cobcsh@notty\n\
             901 900 901 901 905 pts/1 {START} -bash\n\
             905 901 905 901 905 pts/1 {START} bash\n\
             991 900 991 900 -1 ? sh -c echo $$; ps\n"
        );
        assert!(discover_new_shell_from_ps(&before, &after).is_none());
    }

    fn parse_remote(output: &str) -> Vec<ProcessEntry> {
        output
            .lines()
            .filter_map(|line| parse_ps_line(line.trim()))
            .collect()
    }

    #[test]
    fn interactive_shell_pid_skips_the_probe_branch() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/1\n\
             901 900 -zsh\n\
             910 900 sh -c echo $$; ps\n\
             920 910 ps -eo pid,ppid,args\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(901));
    }

    #[test]
    fn interactive_shell_pid_supports_a_fish_wrapper() {
        let output = format!(
            "911\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/2\n\
             901 900 -fish\n\
             910 900 fish -c sh -c 'echo $$; ps'\n\
             911 910 sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(901));
    }

    #[test]
    fn interactive_shell_pid_finds_a_shell_behind_a_login_wrapper() {
        // Managed SSH configurations can put the interactive shell behind a
        // ForceCommand or a wrapper process. That shell is not a direct child
        // of sshd, but it is still the only shell branch in this connection.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/4\n\
             901 900 /usr/local/bin/session-wrapper\n\
             920 901 -bash\n\
             930 901 sftp-server\n\
             910 900 sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(920));
    }

    #[test]
    fn interactive_shell_pid_uses_the_deepest_shell_in_one_wrapper_branch() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/4\n\
             901 900 screen -S work\n\
             920 901 -bash\n\
             930 920 bash\n\
             910 900 sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(930));
    }

    #[test]
    fn interactive_shell_pid_rejects_ambiguous_shell_branches() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/4\n\
             901 900 wrapper-a\n\
             920 901 -bash\n\
             902 900 wrapper-b\n\
             921 902 -zsh\n\
             910 900 sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), None);
    }

    const FOREGROUND_HEADER: &str = "    PID    PPID    PGID     SID   TPGID TT COMMAND";

    #[test]
    fn extended_ps_row_keeps_start_time_before_the_command() {
        let entry = parse_ps_line("901 900 901 901 901 pts/1 Sun Dec 14 14:02:17 2026 -bash")
            .expect("extended process row");
        assert_eq!(
            entry.started_at.as_deref(),
            Some("Sun Dec 14 14:02:17 2026")
        );
        assert_eq!(entry.name, "-bash");
        assert_eq!(entry.terminal.expect("terminal columns").tty, "pts/1");
    }

    /// A csh login wrapper: `901` is the wrapper the sshd spawned (still in the
    /// login directory) and `902` is the shell the user types into. `tpgid` is
    /// the foreground process group of `pts/1`; the probe branch has no TTY.
    fn csh_wrapper_snapshot(tpgid: u32, extra_rows: &str) -> String {
        format!(
            "920\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: tester@pts/1\n\
             901 900 901 901 {tpgid} pts/1 /usr/bin/csh -c csh\n\
             902 901 902 901 {tpgid} pts/1 -sh\n\
             920 900 920 900 -1 ? sh -c echo $$; ps\n\
             930 920 930 900 -1 ? ps -ww -axo pid,ppid,pgid,sid,tpgid,tty,args\n\
             {extra_rows}"
        )
    }

    #[test]
    fn foreground_columns_keep_a_direct_bash_shell() {
        let output = format!(
            "920\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: me@pts/1\n\
             901 900 901 901 901 pts/1 -bash\n\
             920 900 920 900 -1 ? sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(901));
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(observation.running_processes, Some(0));
    }

    #[test]
    fn foreground_group_selects_the_shell_behind_a_csh_wrapper() {
        // At the prompt the foreground group is the nested shell itself, while
        // the wrapper's own cwd is the login directory.
        let output = csh_wrapper_snapshot(902, "");
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(902));
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(
            observation.running_processes,
            Some(0),
            "the nested interactive shell is not a running user program"
        );
    }

    #[test]
    fn foreground_command_resolves_to_the_shell_that_started_it() {
        let output = csh_wrapper_snapshot(950, "950 902 950 901 950 pts/1 sleep 300\n");
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(902));
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(observation.running_processes, Some(1));
    }

    #[test]
    fn foreground_pipeline_resolves_through_its_process_group() {
        let output = csh_wrapper_snapshot(
            960,
            "960 902 960 901 960 pts/1 grep needle\n\
             961 902 960 901 960 pts/1 cat notes.txt\n",
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(902));
    }

    #[test]
    fn foreground_group_survives_the_group_leader_exiting() {
        // Only a non-leader member of the foreground group is left; it still
        // walks up to the same shell.
        let output = csh_wrapper_snapshot(960, "961 902 960 901 960 pts/1 cat notes.txt\n");
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(902));
    }

    #[test]
    fn interactive_shell_pid_falls_back_without_foreground_columns() {
        // A host whose `ps` rejected `pgid,sid,tpgid,tty` keeps the old
        // tree-shape selection: the first direct shell child is the wrapper.
        let output = format!(
            "920\n{REMOTE_HEADER}\n\
             900 700 sshd: tester@pts/1\n\
             901 900 /usr/bin/csh -c csh\n\
             902 901 -sh\n\
             920 900 sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(901));
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(observation.running_processes, Some(1));
    }

    #[test]
    fn foreground_columns_reject_ambiguous_terminal_branches() {
        // Two terminals under one connection: the foreground group names one of
        // them, but picking either would probe a guessed pane.
        let output = format!(
            "920\n{FOREGROUND_HEADER}\n\
             900 700 900 900 -1 ? sshd: tester@pts/1\n\
             901 900 901 901 902 pts/1 wrapper-a\n\
             902 901 902 901 902 pts/1 -bash\n\
             903 900 903 903 905 pts/2 wrapper-b\n\
             905 903 905 903 905 pts/2 -zsh\n\
             920 900 920 900 -1 ? sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), None);
        let observation =
            observe_processes_from_ps(&output, &registry()).expect("trusted process snapshot");
        assert_eq!(observation.running_processes, None);
    }

    #[test]
    fn interactive_shell_pid_needs_a_trusted_root() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@notty\n\
             910 900 sh -c echo $$; ps\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), None);
    }

    #[test]
    fn remote_ps_snapshot_without_a_match_reports_none() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/1\n\
             901 900 -zsh\n\
             910 900 sh -c echo $$; ps\n\
             920 910 ps -eo pid,ppid,args\n"
        );
        assert_eq!(
            identify_agent_from_ps(&output, &registry()),
            ProcessProbe::Snapshot(None)
        );
    }

    #[test]
    fn remote_probe_is_unavailable_when_ps_is_missing() {
        assert_eq!(
            identify_agent_from_ps("910\n", &registry()),
            ProcessProbe::Unavailable
        );
        assert_eq!(
            identify_agent_from_ps("", &registry()),
            ProcessProbe::Unavailable
        );
    }

    #[test]
    fn remote_probe_is_unavailable_without_a_sibling_session() {
        // The exec shell's parent has no other child, so the interactive shell
        // is not under this root; reporting "no agent" would be unsafe.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@notty\n\
             910 900 sh -c echo $$; ps\n\
             920 910 ps -eo pid,ppid,args\n"
        );
        assert_eq!(
            identify_agent_from_ps(&output, &registry()),
            ProcessProbe::Unavailable
        );
    }

    #[test]
    fn remote_probe_supports_a_fish_login_shell_through_the_sh_wrapper() {
        // fish -c sh -c '...' adds one level before the probe shell, and a
        // non-shell child of the login shell must not be mistaken for the
        // interactive session. The -fish sibling is the real anchor.
        let output = format!(
            "911\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/2\n\
             901 900 -fish\n\
             910 900 fish -c sh -c 'echo $$; ps'\n\
             911 910 sh -c echo $$; ps\n\
             912 910 /usr/lib/openssh/sftp-server\n\
             920 911 ps -eo pid,ppid,args\n\
             930 901 node /home/me/lib/node_modules/@anthropic-ai/claude-code/cli.js\n"
        );
        let probe = identify_agent_from_ps(&output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected an agent, got {probe:?}");
        };
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.pid, 930);
    }

    #[test]
    fn remote_probe_finds_the_sshd_root_without_a_shell_sibling() {
        // A login shell can be a non-shell program (tmux/screen). The sshd
        // name anchors the root even when the sibling is not a shell.
        let output = format!(
            "911\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/3\n\
             901 900 tmux new -A -s main\n\
             910 900 fish -c sh -c 'echo $$; ps'\n\
             911 910 sh -c echo $$; ps\n\
             920 911 ps -eo pid,ppid,args\n\
             930 901 claude\n"
        );
        let probe = identify_agent_from_ps(&output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected an agent, got {probe:?}");
        };
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.pid, 930);
    }

    #[test]
    fn remote_probe_ignores_agents_from_another_login_session() {
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             800 700 sshd: me@pts/0\n\
             801 800 -bash\n\
             805 801 claude\n\
             900 700 sshd: me@trailing\n\
             901 900 -bash\n\
             910 900 sh -c echo $$; ps\n"
        );
        assert_eq!(
            identify_agent_from_ps(&output, &registry()),
            ProcessProbe::Snapshot(None)
        );
    }

    #[test]
    fn remote_probe_parses_a_busybox_snapshot() {
        // Alpine: BusyBox `ps` prints its own header and the login shell is a
        // plain `-ash`; an agent under it must still be attributed.
        let output = "910\n  PID  PPID COMMAND\n\
             1 0 init\n\
             900 1 sshd: me@pts/0\n\
             901 900 -ash\n\
             910 900 sh -c echo $$; ps -w -o pid,ppid,args\n\
             920 910 ps -w -o pid,ppid,args\n\
             930 901 node /usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js\n";
        let probe = identify_agent_from_ps(output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected an agent, got {probe:?}");
        };
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.pid, 930);
        assert_eq!(found.kind, ProcessMatchKind::Wrapper);
    }

    #[test]
    fn remote_probe_recognizes_a_busybox_applet_login_shell() {
        // `busybox sh` is the Alpine login shell; it must count as a shell
        // sibling so the connection root can be found.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 700 sshd: me@pts/0\n\
             901 900 busybox sh\n\
             910 900 sh -c echo $$; ps\n\
             930 901 claude\n"
        );
        assert_eq!(interactive_shell_pid_from_ps(&output), Some(901));
        let probe = identify_agent_from_ps(&output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected the busybox shell branch to be attributed, got {probe:?}");
        };
        assert_eq!(found.pid, 930);
    }

    #[test]
    fn a_busybox_non_shell_applet_does_not_anchor_the_root() {
        // Only shell applets identify the interactive session; `busybox httpd`
        // must not make a renamed container root look trustworthy.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 1 containerd-shim\n\
             901 900 busybox httpd -f\n\
             910 900 sh -c echo $$; ps\n"
        );
        assert_eq!(
            identify_agent_from_ps(&output, &registry()),
            ProcessProbe::Unavailable
        );
    }

    #[test]
    fn a_busybox_default_ps_without_ppid_is_unavailable() {
        // BusyBox `ps` without `-o` prints `PID USER TIME COMMAND`; the process
        // tree cannot be rebuilt, so the probe must not report "no agent".
        let output = "910\n  PID  USER     TIME  COMMAND\n\
                      900  me       0:00 sshd: me@pts/0\n\
                      910  me       0:00 sh -c echo $$; ps\n";
        assert_eq!(
            identify_agent_from_ps(output, &registry()),
            ProcessProbe::Unavailable
        );
    }

    #[test]
    fn a_container_sshd_as_pid_one_does_not_widen_the_root() {
        // `sshd -D` is PID 1 in many containers and OpenSSH 9.8+ names the
        // connection process `sshd-session`. The connection process is the
        // root; PID 1 would include other sessions as well.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             1 0 sshd -D\n\
             900 1 sshd-session: me@pts/0\n\
             901 900 -ash\n\
             910 900 sh -c echo $$; ps\n\
             930 901 claude\n"
        );
        let probe = identify_agent_from_ps(&output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected an agent, got {probe:?}");
        };
        assert_eq!(found.pid, 930);
    }

    #[test]
    fn a_renamed_container_root_is_found_through_its_shell_sibling() {
        // Container supervisors can replace the sshd process name; the
        // interactive shell sibling still identifies the root.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             900 1 containerd-shim\n\
             901 900 -ash\n\
             910 900 sh -c echo $$; ps\n\
             930 901 claude\n"
        );
        let probe = identify_agent_from_ps(&output, &registry());
        let ProcessProbe::Snapshot(Some(found)) = probe else {
            panic!("expected an agent, got {probe:?}");
        };
        assert_eq!(found.pid, 930);
    }

    #[test]
    fn a_container_namespace_boundary_is_unavailable() {
        // The exec shell's parent (the host's sshd) is not visible from inside
        // the container, so there is no trustworthy root.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             901 1 -ash\n\
             910 700 sh -c echo $$; ps\n\
             930 901 claude\n"
        );
        assert_eq!(
            identify_agent_from_ps(&output, &registry()),
            ProcessProbe::Unavailable
        );
    }

    #[test]
    fn the_probe_never_climbs_from_the_connection_to_the_listener() {
        // If the connection process has no visible sibling, walking up to the
        // listener would attribute another login session's agent to this pane.
        // Staying Unavailable leaves the existing badge alone instead.
        let output = format!(
            "910\n{REMOTE_HEADER}\n\
             1 0 sshd -D\n\
             800 1 sshd: other@pts/1\n\
             801 800 -bash\n\
             805 801 claude\n\
             900 1 sshd: me@notty\n\
             910 900 sh -c echo $$; ps\n"
        );
        assert_eq!(
            identify_agent_from_ps(&output, &registry()),
            ProcessProbe::Unavailable
        );
    }

    #[test]
    fn only_script_and_shell_hosts_need_a_command_line() {
        assert!(needs_command_line("node.exe"));
        assert!(needs_command_line("C:\\Program Files\\Git\\bin\\bash.exe"));
        assert!(!needs_command_line("claude.exe"));
        assert!(!needs_command_line("ping.exe"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ps_command_reads_start_time_from_real_procps() {
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(PS_COMMAND)
            .output()
            .expect("run PS_COMMAND");
        assert!(output.status.success(), "PS_COMMAND failed");
        let text = String::from_utf8_lossy(&output.stdout);
        let (_, processes) = parse_probe(&text).expect("parse real ps output");
        let current = processes
            .iter()
            .find(|entry| entry.pid == std::process::id())
            .expect("current process in ps output");
        assert!(
            current.started_at.is_some(),
            "procps must expose lstart for the current process"
        );
    }
}
