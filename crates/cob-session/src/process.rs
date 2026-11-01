//! Process snapshots for attributing agents to a pane.
//!
//! `cob-agent` owns the matching rules; this module only talks to the OS. A
//! watcher thread rescans the shell's descendants and forwards changes to the
//! actor, which applies them to the status tracker. Scanning stays off the
//! actor thread so a slow process enumeration can never delay terminal output
//! or a resize.

use std::collections::HashMap;
use std::thread;
use std::time::Duration;

use cob_agent::{ProcessMatch, RegistryAgent, descendant_pids, identify_agent, needs_command_line};
use crossbeam_channel::Sender as CbSender;

use crate::actor::{Feed, SessionId};

/// How often the pane's process tree is rescanned. Attribution only changes
/// when an agent starts or exits, so a slower cadence than the 100 ms screen
/// poll is enough and keeps Toolhelp/`/proc` work low.
pub const PROCESS_POLL: Duration = Duration::from_millis(750);

/// A shell that spawned a build or a test runner can have many descendants;
/// only the first slice is classified with command lines.
const MAX_CLASSIFIED_DESCENDANTS: usize = 128;

/// Consecutive snapshots without the shell before the watcher gives up. One
/// missing snapshot right after startup is a race, a lasting absence means the
/// session is ending.
const MISSING_SHELL_LIMIT: u32 = 3;

/// Start the process watcher for a local pane. `shell_pid` is the direct child
/// of the PTY; its descendants are what the user is running.
pub(crate) fn spawn_watcher(
    id: SessionId,
    shell_pid: u32,
    registry: Vec<RegistryAgent>,
    feed: CbSender<Feed>,
) {
    if !platform::SUPPORTED {
        return;
    }
    if let Err(error) = thread::Builder::new()
        .name(format!("{}-proc-{id}", cob_brand::SLUG))
        .spawn(move || watch(shell_pid, registry, feed))
    {
        log::warn!("process watcher for session {id} failed to start: {error}");
    }
}

fn watch(shell_pid: u32, registry: Vec<RegistryAgent>, feed: CbSender<Feed>) {
    let mut missing = 0u32;
    loop {
        match scan(shell_pid, &registry) {
            Ok(Some(found)) => {
                missing = 0;
                // Re-publish every poll, not only on change: typing another
                // agent's name inside a running agent reaches the line editor
                // and can misattribute the pane, so the process tree must
                // reassert itself. The actor ignores a same-id update.
                if feed.send(Feed::Agent(Some(found))).is_err() {
                    return;
                }
            }
            Ok(None) => {
                // Publish every empty result, not only the first one: the
                // actor uses "no agent in the tree" to expire a typed command
                // that never started (for example a CLI the user did not
                // install). The shell may also be invisible in the very first
                // snapshot or while exiting, so keep polling briefly.
                if feed.send(Feed::Agent(None)).is_err() {
                    return;
                }
                missing += 1;
                if missing >= MISSING_SHELL_LIMIT {
                    return;
                }
            }
            Err(()) => {
                missing += 1;
                if missing >= MISSING_SHELL_LIMIT {
                    return;
                }
            }
        }
        thread::sleep(PROCESS_POLL);
    }
}

/// `Err` means the platform could not produce a snapshot. `Ok(None)` means the
/// shell no longer exists; `Ok(Some)` carries the identified agent, if any.
fn scan(shell_pid: u32, registry: &[RegistryAgent]) -> Result<Option<ProcessMatch>, ()> {
    let mut processes = platform::snapshot();
    if processes.is_empty() {
        return Err(());
    }
    if !processes.iter().any(|entry| entry.pid == shell_pid) {
        return Ok(None);
    }

    let index: HashMap<u32, usize> = processes
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.pid, index))
        .collect();
    let mut classified = vec![shell_pid];
    classified.extend(
        descendant_pids(shell_pid, &processes)
            .into_iter()
            .take(MAX_CLASSIFIED_DESCENDANTS),
    );
    for pid in classified {
        let Some(&position) = index.get(&pid) else {
            continue;
        };
        let entry = &mut processes[position];
        if entry.command.is_some() || !needs_command_line(&entry.name) {
            continue;
        }
        entry.command = platform::command_line(pid);
    }
    Ok(identify_agent(shell_pid, &processes, registry))
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessCommandLineInformation,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, UNICODE_STRING};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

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
                            name,
                            command: None,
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
                name,
                command: None,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_agent::{ProcessMatchKind, resolve_registry};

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
        spawn_watcher(0, root, resolve_registry(&[], &[]), feed);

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
}
