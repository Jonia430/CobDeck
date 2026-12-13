//! Durable shell command history shared by the panes of one scope.
//!
//! The model and single command suggestion live in [`cob_history`]; this module
//! owns the file. A scope is this machine (`history/local.json`) or one SSH host
//! (`history/<user>@<host>-<port>.json`), so commands from one server are
//! never offered on another. Windows of the same scope write the same file, so
//! a write re-reads it first and merges entries another window recorded since
//! this one loaded it. Without that merge, the last window to exit would
//! silently erase the others' commands.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use async_channel::{Receiver, Sender};
use cob_history::{CommandHistory, DEFAULT_LIMIT};
use cob_term_gpui::TerminalHistory;

/// The on-disk form. A version-less object leaves room for a future migration
/// without changing the file name.
#[derive(Default, serde::Deserialize, serde::Serialize)]
struct HistoryFile {
    #[serde(default)]
    commands: Vec<String>,
}

/// The store keeps the in-memory list and a background writer. Persisting a
/// command re-reads and rewrites a small JSON file with an `fsync`; doing that
/// on the UI thread delayed the Enter key itself (very visible on a slow disk
/// or VM), so the write happens on its own thread and the UI only updates
/// memory.
pub(crate) struct CommandHistoryStore {
    path: PathBuf,
    history: Arc<Mutex<CommandHistory>>,
    writer: Mutex<Option<HistoryWriter>>,
}

struct HistoryWriter {
    jobs: Sender<HistoryWrite>,
    handle: JoinHandle<()>,
}

enum HistoryWrite {
    /// Persist the newest in-memory list. A reply is signalled after the
    /// write, which is how an explicit flush waits for the file.
    Persist { reply: Option<Sender<()>> },
    /// Write anything already queued, then stop the writer.
    Shutdown,
}

impl CommandHistoryStore {
    /// Load the shared file. A missing or malformed file starts an empty
    /// history: losing suggestions is harmless, refusing to start is not.
    pub(crate) fn load(path: PathBuf) -> Arc<Self> {
        let commands = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<HistoryFile>(&bytes) {
                Ok(file) => file.commands,
                Err(error) => {
                    log::warn!("command history {}: {error}", path.display());
                    Vec::new()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                log::warn!("command history {}: {error}", path.display());
                Vec::new()
            }
        };
        let history = Arc::new(Mutex::new(CommandHistory::from_entries(
            commands,
            DEFAULT_LIMIT,
        )));
        let (jobs, work) = async_channel::unbounded();
        let worker_path = path.clone();
        let worker_history = Arc::clone(&history);
        let writer = std::thread::Builder::new()
            .name(format!("{}-history-writer", cob_brand::SLUG))
            .spawn(move || write_commands(worker_path, worker_history, work))
            .map(|handle| HistoryWriter { jobs, handle })
            .map_err(|error| log::warn!("command history: cannot start writer: {error}"))
            .ok();
        Arc::new(Self {
            path,
            history,
            writer: Mutex::new(writer),
        })
    }

    /// Merge commands another window wrote. Called once when a new prompt is
    /// started so the per-keystroke suggestion path can stay in memory.
    pub(crate) fn refresh_file(&self) {
        let mut history = self.lock();
        Self::merge_file(&self.path, &mut history);
    }

    /// The most recent command matching `prefix`, without re-reading the file.
    /// A disk read per character would be wasteful.
    pub(crate) fn cached_suggestion(&self, prefix: &str) -> Option<String> {
        self.lock().matches(prefix, 1).into_iter().next()
    }

    /// Record a command about to run. The in-memory list changes immediately;
    /// the file is merged and rewritten on the writer thread, so the Enter key
    /// reaches the shell without waiting for an `fsync`.
    pub(crate) fn record(&self, command: &str) {
        let mut history = self.lock();
        if !history.record(command) {
            return;
        }
        drop(history);
        self.schedule_persist(None);
    }

    /// Append commands the user ran before this feature existed (PSReadLine or
    /// a remote `~/.bash_history`) as the oldest entries, then persist them.
    /// `commands` must be most-recent first, like the store itself.
    pub(crate) fn import_older(&self, commands: impl IntoIterator<Item = String>) {
        let changed = {
            let mut history = self.lock();
            let before = history.entries().len();
            // Entries another window recorded are newer than the imported ones.
            Self::merge_file(&self.path, &mut history);
            history.merge_older(commands);
            history.entries().len() != before
        };
        if changed {
            self.flush();
        }
    }

    /// Wait until every recorded command has reached the file. Startup import
    /// and tests need the file to be current; the Enter path never calls this.
    pub(crate) fn flush(&self) {
        let (reply, done) = async_channel::bounded(1);
        if self.schedule_persist(Some(reply)) {
            let _ = done.recv_blocking();
        }
    }

    fn schedule_persist(&self, reply: Option<Sender<()>>) -> bool {
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(writer) = writer.as_ref() else {
            return false;
        };
        match writer.jobs.try_send(HistoryWrite::Persist { reply }) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("command history: writer is gone: {error}");
                false
            }
        }
    }

    /// Append entries another window wrote that this one has not seen.
    fn merge_file(path: &std::path::Path, history: &mut CommandHistory) {
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(file) = serde_json::from_slice::<HistoryFile>(&bytes)
        {
            history.merge_older(file.commands);
        }
    }

    fn write_entries(path: &std::path::Path, commands: Vec<String>) {
        let file = HistoryFile { commands };
        let Ok(bytes) = serde_json::to_vec(&file) else {
            return;
        };
        if let Err(error) = cob_persist::write_atomic(path, &bytes) {
            log::warn!("command history {}: {error}", path.display());
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CommandHistory> {
        self.history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl TerminalHistory for CommandHistoryStore {
    fn refresh_file(&self) {
        self.refresh_file();
    }

    fn cached_suggestion(&self, prefix: &str) -> Option<String> {
        self.cached_suggestion(prefix)
    }

    fn record(&self, command: &str) {
        self.record(command);
    }
}

impl Drop for CommandHistoryStore {
    fn drop(&mut self) {
        let Some(writer) = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        else {
            return;
        };
        // The channel is FIFO, so a Shutdown queued after a Persist still
        // writes that Persist before the thread exits.
        let _ = writer.jobs.try_send(HistoryWrite::Shutdown);
        let _ = writer.handle.join();
    }
}

/// The writer thread: coalesce queued persists, merge what other windows
/// wrote, and rewrite the file outside the history lock so a slow `fsync`
/// never blocks the prompt suggestion or the next Enter.
fn write_commands(
    path: PathBuf,
    history: Arc<Mutex<CommandHistory>>,
    jobs: Receiver<HistoryWrite>,
) {
    loop {
        let Ok(first) = jobs.recv_blocking() else {
            break;
        };
        let mut batch = vec![first];
        while let Ok(job) = jobs.try_recv() {
            batch.push(job);
        }
        let mut dirty = false;
        let mut stop = false;
        let mut reply = None;
        for job in batch {
            match job {
                HistoryWrite::Persist { reply: job_reply } => {
                    dirty = true;
                    if job_reply.is_some() {
                        reply = job_reply;
                    }
                }
                HistoryWrite::Shutdown => stop = true,
            }
        }
        if dirty {
            let commands = {
                let mut history = history
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                CommandHistoryStore::merge_file(&path, &mut history);
                history.entries().to_vec()
            };
            CommandHistoryStore::write_entries(&path, commands);
        }
        if let Some(reply) = reply {
            let _ = reply.try_send(());
        }
        if stop {
            break;
        }
    }
}

/// Commands from a shell history file, oldest first.
///
/// One parser for the formats the app can meet: bash (`command`, optionally
/// preceded by a `#<unix time>` line), zsh extended history
/// (`: <start>:<elapsed>;<command>`), fish (`- cmd: <command>`, with `- when:`
/// metadata lines) and PowerShell's PSReadLine file (one command per line).
pub(crate) fn parse_history(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            // fish indents its metadata under the entry it belongs to.
            let line = line.trim_start().trim_end_matches('\r');
            let command = if let Some(rest) = line.strip_prefix("- cmd: ") {
                rest
            } else if line.starts_with("when:") || line.starts_with("paths:") {
                // fish metadata under the preceding `- cmd:` entry.
                return None;
            } else if line.starts_with("- ") {
                // fish metadata (`- when: ...`) or an unknown field.
                return None;
            } else if let Some(rest) = line.strip_prefix(": ") {
                // zsh extended history: `: <start>:<elapsed>;<command>`.
                let (meta, command) = rest.split_once(';')?;
                let stamped = meta
                    .split(':')
                    .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()));
                if !stamped {
                    return None;
                }
                command
            } else if let Some(rest) = line.strip_prefix('#')
                && !rest.is_empty()
                && rest.chars().all(|ch| ch.is_ascii_digit())
            {
                // bash's optional timestamp marker.
                return None;
            } else {
                line
            };
            let command = command.trim();
            (!command.is_empty()).then(|| command.to_string())
        })
        .collect()
}

/// Import the PowerShell history this user already has. PSReadLine is started
/// for every local PowerShell pane, so its file is where the commands typed in
/// any PowerShell window live; the app relocates it to its state directory
/// when the default path is not writable.
pub(crate) fn seed_local_history(store: &CommandHistoryStore, state_path: &std::path::Path) {
    let mut commands = Vec::new();
    for path in psreadline_paths(state_path) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        commands.extend(parse_history(&text));
    }
    if !commands.is_empty() {
        // The files are oldest-first; the store is most-recent first.
        commands.reverse();
        log::debug!(
            "command history: imported {} local commands",
            commands.len()
        );
        store.import_older(commands);
    }
}

fn psreadline_paths(state_path: &std::path::Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(config) = dirs::config_dir() {
        // Windows PowerShell 5.1 and PowerShell 7 keep separate files.
        paths.push(
            config
                .join("Microsoft")
                .join("Windows")
                .join("PowerShell")
                .join("PSReadLine")
                .join("ConsoleHost_history.txt"),
        );
        paths.push(
            config
                .join("Microsoft")
                .join("PowerShell")
                .join("PSReadLine")
                .join("ConsoleHost_history.txt"),
        );
    }
    if let Some(dir) = state_path.parent() {
        paths.push(dir.join("psreadline").join("ConsoleHost_history.txt"));
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cobdeck-command-history-{name}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_recorded_command_survives_a_reload() {
        let dir = temp_dir("reload");
        let path = dir.join("command-history.json");
        let first = CommandHistoryStore::load(path.clone());
        first.record("cargo test");
        first.record("git status");
        first.flush();

        let second = CommandHistoryStore::load(path);
        assert_eq!(
            second.cached_suggestion("git").as_deref(),
            Some("git status")
        );
        assert_eq!(
            second.cached_suggestion("cargo").as_deref(),
            Some("cargo test")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_history_files_are_parsed() {
        // bash, with the optional unix-time markers.
        assert_eq!(
            parse_history("#1700000000\nls -la\ngit status\n#1700000001\n"),
            ["ls -la", "git status"]
        );
        // zsh extended history.
        assert_eq!(
            parse_history(": 1700000000:0;echo hi\n: 1700000001:0;git log\n"),
            ["echo hi", "git log"]
        );
        // fish stores its own metadata lines.
        assert_eq!(
            parse_history("- cmd: cargo test\n  when: 1700000000\n- cmd: ls\n"),
            ["cargo test", "ls"]
        );
        // PSReadLine is one command per line.
        assert_eq!(
            parse_history("Get-ChildItem\r\ncargo build\r\n"),
            ["Get-ChildItem", "cargo build"]
        );
        assert!(parse_history("").is_empty());
        assert!(parse_history("- when: 1\n: not-a-stamp;x\n").is_empty());
    }

    #[test]
    fn imported_history_is_merged_as_older_entries() {
        let dir = temp_dir("import");
        let path = dir.join("command-history.json");
        let store = CommandHistoryStore::load(path.clone());
        store.record("new command");
        store.import_older(vec!["old one".to_string(), "new command".to_string()]);

        assert_eq!(store.cached_suggestion("old").as_deref(), Some("old one"));
        let reloaded = CommandHistoryStore::load(path);
        assert_eq!(
            reloaded.cached_suggestion("old").as_deref(),
            Some("old one")
        );
        assert_eq!(
            reloaded.cached_suggestion("new").as_deref(),
            Some("new command")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imported_commands_keep_the_most_recent_first() {
        let dir = temp_dir("import-order");
        let store = CommandHistoryStore::load(dir.join("command-history.json"));
        // A history file is oldest-first; import reverses it.
        let mut commands = parse_history("git switch main\ngit status\n");
        commands.reverse();
        store.import_older(commands);
        assert_eq!(
            store.cached_suggestion("git").as_deref(),
            Some("git status")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_window_sees_commands_recorded_after_it_loaded() {
        let dir = temp_dir("stale");
        let path = dir.join("command-history.json");
        // A remote window is created before the user types in a local pane;
        // its copy must pick the command up without a restart.
        let stale = CommandHistoryStore::load(path.clone());
        let writer = CommandHistoryStore::load(path.clone());
        writer.record("git status");
        writer.flush();
        stale.refresh_file();
        assert_eq!(
            stale.cached_suggestion("git").as_deref(),
            Some("git status")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_merges_what_another_window_recorded() {
        let dir = temp_dir("merge");
        let path = dir.join("command-history.json");
        let left = CommandHistoryStore::load(path.clone());
        let right = CommandHistoryStore::load(path.clone());

        left.record("left one");
        left.flush();
        // `right` still has the history from load time; its write must keep
        // the command `left` just persisted.
        right.record("right one");
        right.flush();

        let reloaded = CommandHistoryStore::load(path);
        assert_eq!(
            reloaded.cached_suggestion("left").as_deref(),
            Some("left one")
        );
        assert_eq!(
            reloaded.cached_suggestion("right").as_deref(),
            Some("right one")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_file_starts_empty_instead_of_failing() {
        let dir = temp_dir("corrupt");
        let path = dir.join("command-history.json");
        std::fs::write(&path, b"not json").unwrap();
        let store = CommandHistoryStore::load(path);
        assert!(store.cached_suggestion("a").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
