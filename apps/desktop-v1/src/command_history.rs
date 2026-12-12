//! Durable shell command history for terminal suggestions.
//!
//! The ordering and matching rules live in `cob-history`; this module only
//! owns the scope-specific JSON file and moves writes off the UI thread.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use async_channel::{Receiver, Sender};
use cob_history::{CommandHistory, DEFAULT_LIMIT};
use cob_term_gpui::TerminalHistory;

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct HistoryFile {
    #[serde(default)]
    commands: Vec<String>,
}

type Writer = (Sender<Vec<String>>, JoinHandle<()>);

pub(crate) struct CommandHistoryStore {
    path: PathBuf,
    history: Arc<Mutex<CommandHistory>>,
    writer: Mutex<Option<Writer>>,
}

impl CommandHistoryStore {
    pub(crate) fn load(path: PathBuf) -> Arc<Self> {
        let commands = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<HistoryFile>(&bytes)
                .map(|file| file.commands)
                .unwrap_or_else(|error| {
                    log::warn!("1.0 command history {}: {error}", path.display());
                    Vec::new()
                }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                log::warn!("1.0 command history {}: {error}", path.display());
                Vec::new()
            }
        };
        let history = Arc::new(Mutex::new(CommandHistory::from_entries(
            commands,
            DEFAULT_LIMIT,
        )));
        let writer = start_writer(path.clone(), history.clone());
        Arc::new(Self {
            path,
            history,
            writer: Mutex::new(writer),
        })
    }

    /// Merge commands another 1.0 window wrote before the next prompt.
    pub(crate) fn refresh_file(&self) {
        let mut history = self.lock();
        merge_file(&self.path, &mut history);
    }

    pub(crate) fn cached_suggestion(&self, prefix: &str) -> Option<String> {
        self.lock().matches(prefix, 1).into_iter().next()
    }

    pub(crate) fn record(&self, command: &str) {
        let snapshot = {
            let mut history = self.lock();
            if !history.record(command) {
                return;
            }
            history.entries().to_vec()
        };
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((sender, _)) = writer.as_ref()
            && let Err(error) = sender.try_send(snapshot)
        {
            log::warn!("1.0 command history: writer is unavailable: {error}");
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
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some((sender, handle)) = writer {
            drop(sender);
            let _ = handle.join();
        }
    }
}

fn start_writer(path: PathBuf, history: Arc<Mutex<CommandHistory>>) -> Option<Writer> {
    let (sender, receiver) = async_channel::unbounded();
    let handle = std::thread::Builder::new()
        .name("cobdeck-v1-history".to_string())
        .spawn(move || write_loop(path, history, receiver))
        .map_err(|error| log::warn!("1.0 command history: cannot start writer: {error}"))
        .ok()?;
    Some((sender, handle))
}

fn write_loop(path: PathBuf, history: Arc<Mutex<CommandHistory>>, jobs: Receiver<Vec<String>>) {
    while let Ok(commands) = jobs.recv_blocking() {
        let mut history = history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        merge_file(&path, &mut history);
        history.merge_older(commands);
        let commands = history.entries().to_vec();
        drop(history);
        write_entries(&path, commands);
    }
}

fn merge_file(path: &Path, history: &mut CommandHistory) {
    if let Ok(bytes) = std::fs::read(path)
        && let Ok(file) = serde_json::from_slice::<HistoryFile>(&bytes)
    {
        history.merge_older(file.commands);
    }
}

fn write_entries(path: &Path, commands: Vec<String>) {
    let file = HistoryFile { commands };
    let Ok(bytes) = serde_json::to_vec(&file) else {
        return;
    };
    if let Err(error) = cob_persist::write_atomic(path, &bytes) {
        log::warn!("1.0 command history {}: {error}", path.display());
    }
}
