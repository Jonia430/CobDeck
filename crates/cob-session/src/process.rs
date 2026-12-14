//! Process snapshots for attributing agents to a pane.
//!
//! `cob-agent` owns the matching rules; this module only talks to the OS. A
//! watcher thread rescans the shell's descendants and forwards changes to the
//! actor, which applies them to the status tracker. Scanning stays off the
//! actor thread so a slow process enumeration can never delay terminal output
//! or a resize.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};

use cob_agent::{
    ProcessEntry, ProcessMatch, RegistryAgent, apply_cached_agent_version, descendant_pids,
    identify_agent, needs_command_line, probe_local_agent_version,
};
use crossbeam_channel::Sender as CbSender;

use crate::actor::{Feed, SessionId};

/// How often the pane's process tree is rescanned. Attribution only changes
/// when an agent starts or exits, so a slower cadence than the 100 ms screen
/// poll is enough and keeps Toolhelp/`/proc` work low.
pub const PROCESS_POLL: Duration = Duration::from_millis(750);

/// The pane's process-tree state used by close confirmations.
///
/// `observed == false` means the platform or remote probe could not tell us
/// anything; callers must then fall back to agent status instead of treating
/// the pane as idle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessActivity {
    pub running_processes: usize,
    pub observed: bool,
}

impl ProcessActivity {
    pub fn observed(running_processes: usize) -> Self {
        Self {
            running_processes,
            observed: true,
        }
    }

    pub fn is_running(self) -> bool {
        self.running_processes > 0
    }
}

/// How long one whole-process snapshot is shared by every watcher. Ten panes
/// each enumerating the process table four times a second was the most
/// expensive part of attribution on Windows; the whole table changes slowly,
/// so a one-second-old snapshot still sees an agent within a poll or two.
const SNAPSHOT_TTL: Duration = Duration::from_secs(1);

/// Per-process command lines are far more expensive than the table itself
/// (OpenProcess + NtQueryInformationProcess / a `/proc` read each). Cached for
/// two poll cycles; a command line practically never changes.
const COMMAND_TTL: Duration = Duration::from_secs(2);

/// Cap on the command-line cache. Pids are recycled, so entries expire by
/// `COMMAND_TTL`; this only bounds the map under pid churn.
const COMMAND_CACHE_LIMIT: usize = 4096;

static SNAPSHOT: Mutex<Option<(Instant, Arc<Vec<ProcessEntry>>)>> = Mutex::new(None);
static COMMANDS: Mutex<Option<(Instant, HashMap<u32, (Instant, Option<String>)>)>> =
    Mutex::new(None);

/// The process table, refreshed at most once per [`SNAPSHOT_TTL`] for all
/// sessions.
fn shared_snapshot() -> Option<Arc<Vec<ProcessEntry>>> {
    let now = Instant::now();
    {
        let guard = SNAPSHOT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((taken, entries)) = guard.as_ref()
            && now.duration_since(*taken) < SNAPSHOT_TTL
        {
            return Some(entries.clone());
        }
    }
    let entries = Arc::new(platform::snapshot());
    if entries.is_empty() {
        return None;
    }
    *SNAPSHOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((Instant::now(), entries.clone()));
    Some(entries)
}

/// A command line from the cache, or a fresh read.
fn cached_command_line(pid: u32) -> Option<String> {
    let now = Instant::now();
    {
        let guard = COMMANDS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, cache)) = guard.as_ref()
            && let Some((taken, value)) = cache.get(&pid)
            && now.duration_since(*taken) < COMMAND_TTL
        {
            return value.clone();
        }
    }
    let value = platform::command_line(pid);
    let mut guard = COMMANDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (_, cache) = guard.get_or_insert_with(|| (now, HashMap::new()));
    if cache.len() >= COMMAND_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(pid, (now, value.clone()));
    value
}

/// The shell plus its descendants, in snapshot order, together with the
/// descendant ids in breadth-first order.
///
/// Only this slice is copied and classified: `identify_agent` walks the tree
/// from the shell, so the rest of the process table is noise. Keeping the
/// relative order preserves the "later entry wins a tie" rule.
fn subtree(shell_pid: u32, processes: &[ProcessEntry]) -> (Vec<ProcessEntry>, Vec<u32>) {
    let descendants = descendant_pids(shell_pid, processes);
    let keep: std::collections::HashSet<u32> = descendants.iter().copied().collect();
    let mut out = Vec::with_capacity(keep.len() + 1);
    for entry in processes {
        if entry.pid == shell_pid || keep.contains(&entry.pid) {
            out.push(entry.clone());
        }
    }
    (out, descendants)
}

/// A shell that spawned a build or a test runner can have many descendants;
/// reading a command line costs an `OpenProcess` + query (or a `/proc` read)
/// per process, so only a slice is classified. The slice is taken
/// **deepest-first**: the agent a pane is running is normally the last process
/// in the chain (`sh -c → node → agent`), and classifying breadth-first let a
/// wide shallow tree of 128 helpers hide it. Taking the deepest slice means
/// the cap can only drop shallow processes, which attribution never prefers.
/// The command-line cache in [`cached_command_line`] keeps repeated polls cheap.
const MAX_CLASSIFIED_DESCENDANTS: usize = 128;

/// Reported once, not once per pane: on a platform without a process-table
/// backend every local pane would otherwise log the same line every spawn.
static UNSUPPORTED_WARNED: Once = Once::new();

/// Consecutive snapshots without the shell before the watcher gives up. One
/// missing snapshot right after startup is a race, a lasting absence means the
/// session is ending.
const MISSING_SHELL_LIMIT: u32 = 3;
/// Consecutive snapshot failures tolerated before the watcher stops. At the
/// 750 ms poll this retries for thirty seconds before giving up.
const SNAPSHOT_ERROR_LIMIT: u32 = 40;

/// Start the process watcher for a local pane. `shell_pid` is the direct child
/// of the PTY; its descendants are what the user is running.
pub(crate) fn spawn_watcher(
    id: SessionId,
    shell_pid: u32,
    registry: Vec<RegistryAgent>,
    feed: CbSender<Feed>,
    poll: Duration,
    activity: Arc<Mutex<ProcessActivity>>,
) {
    if !platform::SUPPORTED {
        // Local process attribution has no backend on this platform (macOS
        // today), so panes there never get a badge from the process tree. Say
        // it once per process: one line per pane spawned would be noise.
        UNSUPPORTED_WARNED.call_once(|| {
            log::warn!(
                "local process attribution is unsupported on {}; agent badges rely on screen \
                 manifests only",
                std::env::consts::OS
            );
        });
        return;
    }
    // A pane that just spawned should not wait out the shared snapshot cache.
    *SNAPSHOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    if let Err(error) = thread::Builder::new()
        .name(format!("{}-proc-{id}", cob_brand::SLUG))
        .spawn(move || watch(shell_pid, registry, feed, poll, activity))
    {
        log::warn!("process watcher for session {id} failed to start: {error}");
    }
}

fn watch(
    shell_pid: u32,
    registry: Vec<RegistryAgent>,
    feed: CbSender<Feed>,
    poll: Duration,
    activity: Arc<Mutex<ProcessActivity>>,
) {
    let mut missing = 0u32;
    let mut errors = 0u32;
    loop {
        match scan(shell_pid, &registry) {
            Ok(ScanOutcome::Agents {
                agent,
                running_processes,
            }) => {
                // The shell is alive. Re-publish every poll, not only on
                // change: typing another agent's name inside a running agent
                // reaches the line editor and can misattribute the pane, so
                // the process tree must reassert itself. The actor ignores a
                // same-id update and uses "no agent in the tree" to expire a
                // typed command that never started.
                missing = 0;
                errors = 0;
                *activity
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    ProcessActivity::observed(running_processes);
                if feed.send(Feed::Agent(agent.clone())).is_err() {
                    return;
                }
                if let Some(found) = &agent
                    && found.agent.version.is_none()
                {
                    let _ = probe_local_agent_version(&found.agent, found.pid);
                }
            }
            Ok(ScanOutcome::ShellMissing) => {
                // Only a missing shell may stop the watcher. Reporting "no
                // agent" must keep polling: the user typically opens the pane
                // first and starts the agent seconds or minutes later, so a
                // run of empty scans says nothing about the shell's health.
                *activity
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    ProcessActivity::observed(0);
                if feed.send(Feed::Agent(None)).is_err() {
                    return;
                }
                errors = 0;
                missing += 1;
                if missing >= MISSING_SHELL_LIMIT {
                    return;
                }
            }
            Err(()) => {
                // A snapshot failure is not proof the shell is gone. Counting
                // it against the shell-missing limit stopped attribution for
                // the rest of the session after three transient errors.
                errors += 1;
                if errors >= SNAPSHOT_ERROR_LIMIT {
                    log::warn!(
                        "process probe for pid {shell_pid} failed {errors} times; giving up"
                    );
                    return;
                }
            }
        }
        thread::sleep(poll);
    }
}

/// Live working directory of a local shell process. `None` when the platform
/// cannot report it (macOS local panes, protected Windows processes).
pub(crate) fn current_dir(pid: u32) -> Option<std::path::PathBuf> {
    platform::current_dir(pid)
}

/// Read the current descendants of a local pane shell for a close action.
///
/// This deliberately takes a fresh snapshot instead of waiting for the
/// 750 ms status watcher: a script may be started and the tab closed within
/// one polling interval. `None` means the process table is unavailable.
pub(crate) fn inspect_activity(shell_pid: u32) -> Option<ProcessActivity> {
    if !platform::SUPPORTED {
        return None;
    }
    let processes = platform::snapshot();
    if processes.is_empty() {
        return None;
    }
    let Some(root) = processes.iter().find(|entry| entry.pid == shell_pid) else {
        return Some(ProcessActivity::observed(0));
    };
    // POSIX `exec` and direct-program sessions can replace the shell process
    // itself. In that case the root is the running program, even when it has
    // no descendants.
    let root_is_program = usize::from(!is_local_shell(&root.name));
    Some(ProcessActivity::observed(
        descendant_pids(shell_pid, &processes).len() + root_is_program,
    ))
}

/// Terminate a local session tree without relying on the PTY host.
///
/// This is the fallback when Windows refuses to assign the shell to a Job
/// (for example because the application itself is already inside a restricted
/// job). Descendants are terminated before their parent so they cannot be
/// reparented and observed as idle while still running.
#[cfg(windows)]
pub(crate) fn terminate_tree(shell_pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    let processes = platform::snapshot();
    let mut pids = descendant_pids(shell_pid, &processes);
    pids.reverse();
    pids.push(shell_pid);
    for pid in pids {
        unsafe {
            let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !process.is_null() {
                TerminateProcess(process, 1);
                CloseHandle(process);
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn descendants_for_test(shell_pid: u32) -> Vec<u32> {
    let processes = platform::snapshot();
    descendant_pids(shell_pid, &processes)
}

#[cfg(test)]
pub(crate) fn process_exists_for_test(pid: u32) -> bool {
    platform::snapshot().iter().any(|entry| entry.pid == pid)
}

fn is_local_shell(name: &str) -> bool {
    let mut name = name.trim_start_matches('-').to_ascii_lowercase();
    if let Some(stem) = name.strip_suffix(".exe") {
        name = stem.to_string();
    }
    matches!(
        name.as_str(),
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
            | "cmd"
            | "powershell"
            | "pwsh"
            | "nu"
            | "nushell"
            | "elvish"
            | "xonsh"
    )
}

/// What one scan of the pane's process tree found.
///
/// The distinction between a dead shell and a live shell without an agent is
/// load-bearing: only a dead shell may stop the watcher. Conflating them made
/// the watcher give up ~2.25 s after the pane opened, before the user had a
/// chance to start any agent.
enum ScanOutcome {
    ShellMissing,
    /// The shell is alive; carries the agent under it, if any, and the number
    /// of descendants that a close action would terminate.
    Agents {
        agent: Option<ProcessMatch>,
        running_processes: usize,
    },
}

/// `Err` means the platform could not produce a snapshot.
fn scan(shell_pid: u32, registry: &[RegistryAgent]) -> Result<ScanOutcome, ()> {
    let snapshot = shared_snapshot().ok_or(())?;
    if !snapshot.iter().any(|entry| entry.pid == shell_pid) {
        return Ok(ScanOutcome::ShellMissing);
    }
    Ok(ScanOutcome::Agents {
        agent: classify_subtree(shell_pid, &snapshot, registry, cached_command_line),
        running_processes: descendant_pids(shell_pid, &snapshot).len(),
    })
}

/// Classify the shell's subtree, reading command lines through `command_line`.
///
/// `descendant_pids` returns breadth-first order; reversing it visits the
/// deepest processes first, so [`MAX_CLASSIFIED_DESCENDANTS`] truncation can
/// only drop shallow processes. The lookup is a parameter so tests can run the
/// same classification against a synthetic tree without the OS.
fn classify_subtree(
    shell_pid: u32,
    processes: &[ProcessEntry],
    registry: &[RegistryAgent],
    mut command_line: impl FnMut(u32) -> Option<String>,
) -> Option<ProcessMatch> {
    let (mut subtree, descendants) = subtree(shell_pid, processes);
    let index: HashMap<u32, usize> = subtree
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.pid, index))
        .collect();
    let classified: Vec<u32> = std::iter::once(shell_pid)
        .chain(
            descendants
                .into_iter()
                .rev()
                .take(MAX_CLASSIFIED_DESCENDANTS),
        )
        .collect();
    for pid in classified {
        let Some(&position) = index.get(&pid) else {
            continue;
        };
        let entry = &mut subtree[position];
        if entry.command.is_some() || !needs_command_line(&entry.name) {
            continue;
        }
        entry.command = command_line(pid);
    }
    let mut found = identify_agent(shell_pid, &subtree, registry);
    if let Some(found) = &mut found {
        apply_cached_agent_version(&mut found.agent, found.pid);
    }
    found
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, UNICODE_STRING};
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    use cob_agent::ProcessEntry;

    pub const SUPPORTED: bool = true;

    pub fn snapshot() -> Vec<ProcessEntry> {
        let mut processes = Vec::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return processes;
            }
            let mut raw = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snapshot, &mut raw) != 0 {
                loop {
                    let name = utf16_string(&raw.szExeFile);
                    if !name.is_empty() {
                        processes.push(ProcessEntry {
                            pid: raw.th32ProcessID,
                            parent: raw.th32ParentProcessID,
                            started_at: None,
                            name,
                            command: None,
                            terminal: None,
                        });
                    }
                    if Process32NextW(snapshot, &mut raw) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }
        processes
    }

    /// The full command line via the documented-as-unstable-but-stable
    /// `ProcessCommandLineInformation` class. Reading the PEB would need
    /// architecture-specific offsets; this call returns a `UNICODE_STRING`
    /// whose buffer lives inside the caller-provided block.
    pub fn command_line(pid: u32) -> Option<String> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut needed = 0u32;
            let status = NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                ptr::null_mut(),
                0,
                &mut needed,
            );
            if status >= 0 || (needed as usize) < size_of::<UNICODE_STRING>() {
                CloseHandle(handle);
                return None;
            }
            let mut buffer = vec![0u8; needed as usize];
            let mut written = 0u32;
            let status = NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast::<c_void>(),
                needed,
                &mut written,
            );
            CloseHandle(handle);
            if status < 0 {
                return None;
            }
            let unicode = ptr::read_unaligned(buffer.as_ptr() as *const UNICODE_STRING);
            if unicode.Buffer.is_null() || unicode.Length == 0 {
                return None;
            }
            let len = (unicode.Length / 2) as usize;
            let units = std::slice::from_raw_parts(unicode.Buffer, len);
            Some(String::from_utf16_lossy(units))
        }
    }

    fn utf16_string(raw: &[u16]) -> String {
        let len = raw.iter().position(|&unit| unit == 0).unwrap_or(raw.len());
        String::from_utf16_lossy(&raw[..len])
    }

    /// Current working directory of another process. Windows has no public
    /// per-process cwd API, so read `RTL_USER_PROCESS_PARAMETERS` through the
    /// PEB. Any failure (protected process, architecture mismatch, older
    /// layout) returns `None` and the caller falls back to the spawn directory.
    pub fn current_dir(pid: u32) -> Option<std::path::PathBuf> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
            if handle.is_null() {
                return None;
            }
            let result = read_current_dir(handle);
            CloseHandle(handle);
            result
        }
    }

    fn read_current_dir(
        handle: windows_sys::Win32::Foundation::HANDLE,
    ) -> Option<std::path::PathBuf> {
        #[repr(C)]
        struct BasicInformation {
            exit_status: i32,
            peb_base_address: *mut c_void,
            affinity_mask: usize,
            base_priority: i32,
            unique_process_id: usize,
            inherited_from_unique_process_id: usize,
        }

        unsafe {
            let mut info: BasicInformation = std::mem::zeroed();
            let mut returned = 0u32;
            let status = NtQueryInformationProcess(
                handle,
                ProcessBasicInformation,
                (&mut info as *mut BasicInformation).cast(),
                size_of::<BasicInformation>() as u32,
                &mut returned,
            );
            if status < 0 || info.peb_base_address.is_null() {
                return None;
            }

            // x64 PEB.ProcessParameters is at 0x20, x86 at 0x10.
            let params_offset = if cfg!(target_pointer_width = "64") {
                0x20
            } else {
                0x10
            };
            let mut params = 0usize;
            let mut read = 0usize;
            if ReadProcessMemory(
                handle,
                info.peb_base_address.cast::<u8>().add(params_offset).cast(),
                (&mut params as *mut usize).cast(),
                size_of::<usize>(),
                &mut read,
            ) == 0
                || read != size_of::<usize>()
                || params == 0
            {
                return None;
            }

            // RTL_USER_PROCESS_PARAMETERS.CurrentDirectory.DosPath is at 0x38
            // on x64 and 0x24 on x86.
            let current_dir_offset = if cfg!(target_pointer_width = "64") {
                0x38
            } else {
                0x24
            };
            let mut unicode: UNICODE_STRING = std::mem::zeroed();
            if ReadProcessMemory(
                handle,
                (params as *const u8).add(current_dir_offset).cast(),
                (&mut unicode as *mut UNICODE_STRING).cast(),
                size_of::<UNICODE_STRING>(),
                &mut read,
            ) == 0
                || unicode.Buffer.is_null()
                || unicode.Length == 0
                || unicode.Length % 2 != 0
            {
                return None;
            }

            let mut units = vec![0u16; unicode.Length as usize / 2];
            if ReadProcessMemory(
                handle,
                unicode.Buffer.cast(),
                units.as_mut_ptr().cast(),
                unicode.Length as usize,
                &mut read,
            ) == 0
                || read != unicode.Length as usize
            {
                return None;
            }
            Some(std::path::PathBuf::from(String::from_utf16_lossy(&units)))
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;

    use cob_agent::ProcessEntry;

    pub const SUPPORTED: bool = true;

    pub fn snapshot() -> Vec<ProcessEntry> {
        let Ok(dir) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut processes = Vec::new();
        for entry in dir.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            // `comm` may contain spaces and parentheses; the fields after the
            // last ')' are stable: state, then ppid.
            let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
                continue;
            };
            if close <= open {
                continue;
            }
            let name = stat[open + 1..close].to_string();
            let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
            let Some(parent) = rest.get(1).and_then(|value| value.parse::<u32>().ok()) else {
                continue;
            };
            processes.push(ProcessEntry {
                pid,
                parent,
                started_at: None,
                name,
                command: None,
                terminal: None,
            });
        }
        processes
    }

    pub fn command_line(pid: u32) -> Option<String> {
        let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        if raw.is_empty() {
            return None;
        }
        let args: Vec<String> = raw
            .split(|&byte| byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        Some(args.join(" "))
    }

    pub fn current_dir(pid: u32) -> Option<std::path::PathBuf> {
        fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use cob_agent::ProcessEntry;

    pub const SUPPORTED: bool = false;

    pub fn snapshot() -> Vec<ProcessEntry> {
        Vec::new()
    }

    pub fn command_line(_pid: u32) -> Option<String> {
        None
    }

    pub fn current_dir(_pid: u32) -> Option<std::path::PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_agent::{ProcessMatchKind, resolve_registry};

    #[test]
    fn current_dir_follows_this_process() {
        if !platform::SUPPORTED {
            return;
        }
        let actual = platform::current_dir(std::process::id()).expect("cwd of this process");
        let expected = std::env::current_dir().expect("current dir");
        assert_eq!(
            actual.canonicalize().ok(),
            expected.canonicalize().ok(),
            "current_dir returned {actual:?}"
        );
    }

    #[test]
    fn the_subtree_holds_only_the_shell_and_its_descendants() {
        let entry = |pid: u32, parent: u32| ProcessEntry {
            pid,
            parent,
            started_at: None,
            name: format!("p{pid}"),
            command: None,
            terminal: None,
        };
        // 1 -> 2 -> 4, 1 -> 3; 9 is unrelated.
        let processes = vec![
            entry(1, 0),
            entry(2, 1),
            entry(3, 1),
            entry(4, 2),
            entry(9, 0),
        ];
        let (subtree, descendants) = subtree(1, &processes);
        let pids: Vec<u32> = subtree.iter().map(|entry| entry.pid).collect();
        assert_eq!(pids, vec![1, 2, 3, 4]);
        assert_eq!(descendants, vec![2, 3, 4]);
        // Order inside the slice is the snapshot order, which the tie-break in
        // `identify_agent` depends on.
        assert!(subtree.windows(2).all(|pair| pair[0].pid < pair[1].pid));
    }

    /// A pane running `bash → node → agent` deep under a wide helper tree: the
    /// agent is the deepest descendant, beyond the classification cap when the
    /// tree is walked breadth-first.
    #[test]
    fn the_deepest_descendant_is_classified_despite_the_cap() {
        let depth = 200u32;
        let mut processes = vec![ProcessEntry {
            pid: 1,
            parent: 0,
            started_at: None,
            name: "bash".to_string(),
            command: None,
            terminal: None,
        }];
        for pid in 2..=depth + 1 {
            processes.push(ProcessEntry {
                pid,
                parent: pid - 1,
                started_at: None,
                name: "node".to_string(),
                command: None,
                terminal: None,
            });
        }
        let deepest = depth + 1;
        let registry = resolve_registry(&[], &[]);
        let mut requested = Vec::new();
        let found = classify_subtree(1, &processes, &registry, |pid| {
            requested.push(pid);
            if pid == deepest {
                Some("node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js".to_string())
            } else {
                Some("node index.js".to_string())
            }
        })
        .expect("a deep script-host agent must be attributed");
        assert_eq!(found.agent.id, "claude");
        assert_eq!(found.pid, deepest);
        assert!(
            requested.contains(&deepest),
            "the deep agent's command line was never read"
        );
        // The cap still bounds the work: the shell plus one deepest slice.
        assert_eq!(requested.len(), MAX_CLASSIFIED_DESCENDANTS + 1);
    }

    #[test]
    fn snapshot_contains_this_process() {
        let processes = platform::snapshot();
        if !platform::SUPPORTED {
            return;
        }
        let id = std::process::id();
        assert!(
            processes.iter().any(|entry| entry.pid == id),
            "own pid {id} missing from snapshot"
        );
    }

    #[cfg(windows)]
    #[test]
    fn command_line_names_the_current_executable() {
        let command = platform::command_line(std::process::id()).expect("command line");
        let exe = std::env::current_exe().expect("current exe");
        let name = exe
            .file_name()
            .expect("exe name")
            .to_string_lossy()
            .to_lowercase();
        assert!(
            command.to_lowercase().contains(&name),
            "command line did not contain {name}: {command}"
        );
    }

    #[test]
    fn direct_programs_are_not_mistaken_for_idle_shells() {
        for shell in ["powershell.exe", "pwsh.exe", "-bash", "cmd.exe", "fish"] {
            assert!(is_local_shell(shell), "{shell} should count as a shell");
        }
        for program in ["python.exe", "node.exe", "cargo.exe", "claude.exe"] {
            assert!(
                !is_local_shell(program),
                "{program} should keep the pane marked as running"
            );
        }
    }

    /// A copy of `cmd.exe` under an agent name: the process tree then contains
    /// an executable that the platform sees as `claude.exe`.
    #[cfg(windows)]
    fn fake_agent(dir: &std::path::Path) -> std::path::PathBuf {
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let source = std::path::Path::new(&system)
            .join("System32")
            .join("cmd.exe");
        let target = dir.join("claude.exe");
        std::fs::create_dir_all(dir).expect("create test dir");
        std::fs::copy(source, &target).expect("copy cmd.exe");
        target
    }

    #[cfg(windows)]
    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::current_dir()
            .expect("cwd")
            .join("target")
            .join("tmp")
            .join(format!("proc-test-{name}-{}", std::process::id()))
    }

    #[cfg(windows)]
    #[test]
    fn watcher_reports_the_agent_and_its_exit() {
        let dir = scratch("watch");
        let agent = fake_agent(&dir);
        let mut child = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd.exe")
                .raw_arg(format!(
                    "/c {} /c ping -n 6 127.0.0.1 >nul",
                    agent.display()
                ))
                .spawn()
                .expect("spawn root")
        };
        let root = child.id();

        let (feed, updates) = crossbeam_channel::unbounded();
        spawn_watcher(
            0,
            root,
            resolve_registry(&[], &[]),
            feed,
            PROCESS_POLL,
            Arc::new(Mutex::new(ProcessActivity::default())),
        );

        // The shell's own command line names the agent too, so the first
        // snapshot may classify the wrapper; the child binary must win once it
        // is visible.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut found = None;
        while std::time::Instant::now() < deadline {
            match updates.recv_timeout(Duration::from_millis(200)) {
                Ok(Feed::Agent(Some(found_agent)))
                    if found_agent.kind == ProcessMatchKind::Direct =>
                {
                    found = Some(found_agent);
                    break;
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }
        let found = found.expect("agent process was not detected");
        assert_eq!(found.agent.id, "claude");
        assert!(
            found.name.eq_ignore_ascii_case("claude.exe"),
            "unexpected process {:?}",
            found.name
        );

        // The watcher re-publishes on every poll so the process tree can
        // correct a typed command; the same agent must arrive again.
        let repeat = updates.recv_timeout(Duration::from_secs(3));
        assert!(
            matches!(&repeat, Ok(Feed::Agent(Some(match_))) if match_.agent.id == "claude"),
            "watcher did not re-publish the agent: {repeat:?}"
        );

        // The root shell exits when the fake agent finishes; the watcher must
        // publish the empty result before it stops.
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut cleared = false;
        while std::time::Instant::now() < deadline {
            if let Ok(Feed::Agent(None)) = updates.recv_timeout(Duration::from_millis(200)) {
                cleared = true;
                break;
            }
        }
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(cleared, "watcher did not report the agent exit");
    }

    /// The normal user flow: open the pane, then start the agent seconds or
    /// minutes later. Empty scans must not be mistaken for a dead shell, or
    /// the watcher stops after `MISSING_SHELL_LIMIT` polls (~2.25 s) and never
    /// sees the agent at all.
    #[cfg(windows)]
    #[test]
    fn watcher_keeps_polling_until_an_agent_starts_later() {
        let dir = scratch("later");
        let agent = fake_agent(&dir);
        // The batch file keeps the agent name out of the root shell's command
        // line, so the root is not classified as a shell wrapper. The first
        // ping holds the pane agent-free for longer than the old limit.
        let script = dir.join("later.bat");
        std::fs::write(
            &script,
            format!(
                "@echo off\r\nping -n 5 127.0.0.1 >nul\r\n\"{}\" /c ping -n 8 127.0.0.1 >nul\r\n",
                agent.display()
            ),
        )
        .expect("write script");
        let mut child = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd.exe")
                .raw_arg(format!("/c \"{}\"", script.display()))
                .spawn()
                .expect("spawn root")
        };
        let root = child.id();

        let (feed, updates) = crossbeam_channel::unbounded();
        spawn_watcher(
            0,
            root,
            resolve_registry(&[], &[]),
            feed,
            PROCESS_POLL,
            Arc::new(Mutex::new(ProcessActivity::default())),
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut empty = 0usize;
        let mut found = None;
        while std::time::Instant::now() < deadline {
            match updates.recv_timeout(Duration::from_millis(200)) {
                Ok(Feed::Agent(None)) => empty += 1,
                Ok(Feed::Agent(Some(found_agent)))
                    if found_agent.kind == ProcessMatchKind::Direct =>
                {
                    found = Some(found_agent);
                    break;
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }
        let found = found.unwrap_or_else(|| {
            let _ = child.kill();
            panic!("agent started after the idle window was not detected");
        });
        assert_eq!(found.agent.id, "claude");
        assert!(
            empty >= MISSING_SHELL_LIMIT as usize,
            "only {empty} empty scans before the agent started"
        );

        // Kill the fake agent before removing the directory it runs from.
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &found.pid.to_string()])
            .output();
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
