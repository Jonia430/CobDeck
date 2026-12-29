//! Long-lived stdio agent on the workspace host. No terminal screen parsing,
//! no login secrets in the wire protocol, and no execution on layout restore.
mod protocol;
mod sessions;

// cmd.exe treats a verbatim drive path as a UNC share and silently changes
// directory to Windows. Use the same drive path for both the CLI and its RPCs.
fn agent_root(root: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(path) = root.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && path.as_bytes().get(1..3)==Some(b":\\") {
        return PathBuf::from(path);
    }
    root
}
#[cfg(test)]
mod tests;

use crate::CoreError;
use cob_agent::{builtin_catalog, chat::{self, Driver}};
use cob_server_protocol::{ChatAction, ChatEvent, ChatInput, ChatReply, ErrorCode, read_frame};
use protocol::{Output, Protocol};
use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

enum Input {
    Line(Vec<u8>),
    End,
    User(ChatInput),
}

static NEXT_WORKER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Session {
    instance: u64,
    ready: Option<ChatEvent>,
    approvals: Vec<ChatEvent>,
    replay: std::collections::VecDeque<ChatEvent>,
    worker: Option<std::thread::JoinHandle<()>>,
    agent: String,
    owner: Option<std::sync::Weak<()>>,
    tx: mpsc::SyncSender<Input>,
    events: async_channel::Receiver<ChatEvent>,
    last_contact: Arc<Mutex<Instant>>,
}

impl Session {
    /// Only the worker touches the subprocess. Resolving paths, starting a
    /// program and writing pipes must not block the UI or the server loop.
    pub fn open(root: PathBuf, id: &str, resume: Option<String>, remote: bool) -> Result<Self, CoreError> {
        let root = agent_root(root);
        let driver = chat::driver(id).ok_or_else(||CoreError::invalid_params("Agent has no chat protocol"))?;
        if resume.as_deref().is_some_and(|s| !chat::valid_session_id(s)) {
            return Err(CoreError::invalid_params("Invalid conversation id"));
        }
        let id = id.to_owned();
        let (tx, rx) = mpsc::sync_channel(32);
        let (events_tx,events) = async_channel::bounded(256);
        let last_contact = Arc::new(Mutex::new(Instant::now()));
        let worker = Worker {
            tx:tx.clone(), rx, events:events_tx, lease:remote.then(|| last_contact.clone()),
        };
        let agent = id.clone();
        let worker = std::thread::Builder::new().name("cob-chat".into()).spawn(move || {
            let result = launch(&root, &id, driver, resume.as_deref()).and_then(|child| {
                worker.run(child, Protocol::new(driver,root.to_string_lossy().into_owned(),resume))
            });
            if let Err(message) = result {
                let _ = worker.events.send_blocking(ChatEvent::Error { message });
            }
        }).map_err(|err|CoreError::new(ErrorCode::Internal,err.to_string()))?;
        Ok(Self { tx, events, last_contact, agent, owner: None, worker: Some(worker),
            instance: NEXT_WORKER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ready: None, approvals: Vec::new(), replay: Default::default(),
        })
    }

    pub fn send(&self, input:ChatInput) -> Result<(), CoreError> {
        self.tx.try_send(Input::User(input))
            .map_err(|_| CoreError::new(ErrorCode::Conflict,"Agent disconnected or input queue full"))
    }

    pub async fn next(&self) -> Option<ChatEvent> {
        self.events.recv().await.ok()
    }

    // Reattach restores the provider session and unanswered requests. Never
    // replay user input, authorization decisions or already-delivered text.
    fn read_hosted(&mut self) -> ChatReply {
        if let Some(event) = self.replay.pop_front() {
            return ChatReply {events: vec![event], closed: false};
        }
        let reply = self.read();
        if self.owner.is_some() {
            for event in &reply.events {
                match event {
                    ChatEvent::Ready { .. } => self.ready = Some(event.clone()),
                    ChatEvent::Permission { .. } => self.approvals.push(event.clone()),
                    ChatEvent::Finished { .. } | ChatEvent::Error { .. } => self.approvals.clear(),
                    _ => {}
                }
            }
        }
        reply
    }

    fn read(&self) -> ChatReply {
        *self.last_contact.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        let mut events = Vec::new();
        // At most one large permission per reply, including after normal events.
        for _ in 0..32 {
            let Ok(event) = self.events.try_recv() else { break };
            let permission = matches!(event, ChatEvent::Permission { .. });
            events.push(event);
            if permission { break; }
        }
        ChatReply { events, closed:self.events.is_closed() && self.events.is_empty() }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.events.close();
    }
}

fn launch(root: &Path, id:&str, driver:Driver, resume: Option<&str>) -> Result<Child, String> {
    let agent = builtin_catalog().into_iter().find(|a|a.id==id).ok_or("Unknown agent")?;
    let path = chat::executable(&agent,true).ok_or_else(||format!("{}: executable '{}' not found on PATH",agent.name,agent.bin))?;
    let mut command = Command::new(path);
    command.current_dir(root).args(driver.args())
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    if let Some(id) = resume {
        match driver {
            Driver::Claude => {command.args(["--resume",id]);}
            Driver::Pi => {command.args(["--session",id]);}
            _=>{}
        }
    }
    command.spawn().map_err(|err|format!("{}: {err}",agent.name))
}

struct Worker {
    tx: mpsc::SyncSender<Input>,
    rx: mpsc::Receiver<Input>,
    events: async_channel::Sender<ChatEvent>,
    lease: Option<Arc<Mutex<Instant>>>,
}

impl Worker {
    fn expired(&self) -> bool {
        self.events.is_closed() || self.lease.as_ref().is_some_and(|time|
            time.lock().unwrap_or_else(|e|e.into_inner()).elapsed() > Duration::from_secs(180))
    }

    fn run(&self, mut child:Child, mut protocol:Protocol) -> Result<(),String> {
        let tx = self.tx.clone();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            while let Ok(Some(line)) = read_frame(&mut stdout) {
                if tx.send(Input::Line(line)).is_err() { return; }
            }
            let _ = tx.send(Input::End);
        });
        // Always drain stderr. Hold only the tail for a failed startup.
        let mut stderr = child.stderr.take().unwrap();
        let tail = Arc::new(Mutex::new(Vec::new()));
        let errors = tail.clone();
        std::thread::spawn(move || {
            let mut buf = [0;4096];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 { break; }
                let mut data = errors.lock().unwrap_or_else(|e| e.into_inner());
                data.extend_from_slice(&buf[..n]);
                let start = data.len().saturating_sub(4096);
                data.drain(..start);
            }
        });
        let mut stdin = child.stdin.take().unwrap();
        let result = self.drive(&mut protocol,&mut stdin,&tail);
        drop(stdin);
        // Close stdin first for an orderly shutdown. Reap only this worker's
        // own child through its live OS handle, never through a process search.
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(30));
        }
        if matches!(child.try_wait(), Ok(None)) { let _ = child.kill(); }
        let _ = child.wait();
        result
    }

    fn drive(&self, protocol:&mut Protocol, stdin:&mut impl Write, tail:&Mutex<Vec<u8>>) -> Result<(),String> {
        let started = Instant::now();
        loop {
            if self.expired() { return Ok(()); }
            if protocol.initializing() && started.elapsed() > Duration::from_secs(90) {
                return Err("Timed out starting the agent. Check its version and sign in from the terminal.".into());
            }
            protocol.expire_account_read(Instant::now());
            for output in protocol.drain() {
                match output {
                    Output::Write(json) => {
                        writeln!(stdin,"{json}").and_then(|_|stdin.flush()).map_err(|e|e.to_string())?;
                    }
                    Output::Emit(mut event) => loop {
                        match self.events.try_send(event) {
                            Ok(()) => break,
                            Err(async_channel::TrySendError::Full(value)) if !self.expired() => {
                                event = value;
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            _ => return Ok(()),
                        }
                    }
                }
            }
            match self.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Input::User(input)) => protocol.input(input)?,
                Ok(Input::Line(line)) => {
                    // Some launchers print a banner before the first frame.
                    if let Ok(frame) = serde_json::from_slice(&line) {
                        protocol.receive(&frame)?;
                    }
                }
                Ok(Input::End) => {
                    let data = tail.lock().unwrap_or_else(|e| e.into_inner());
                    return Err(format!("Agent exited. {}", String::from_utf8_lossy(&data).trim()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Ok(()),
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Chats(HashMap<String,Session>);

impl Chats {
    pub(crate) fn has_live_sessions(&self) -> bool {
        self.0.values().any(|session| !session.events.is_closed())
    }

    pub(crate) fn exchange(&mut self, root:&Path, handle:String, action:ChatAction) -> Result<ChatReply,CoreError> {
        self.exchange_owned(root, handle, action, None)
    }

    pub(crate) fn live_handles(&self) -> impl Iterator<Item = (&String, u64)> {
        self.0.iter().filter(|(_, s)| !s.events.is_closed()).map(|(id, s)| (id, s.instance))
    }

    pub(crate) fn stop_all(&mut self) -> Vec<std::thread::JoinHandle<()>> {
        self.0.drain().filter_map(|(_, mut session)| {
            session.events.close();
            session.worker.take()
        }).collect()
    }

    // A stable pane id can reclaim its worker after a transport loss, but a
    // second live connection may never consume events or send approvals.
    pub(crate) fn exchange_owned(
        &mut self, root: &Path, handle: String, action: ChatAction, owner: Option<&Arc<()>>,
    ) -> Result<ChatReply, CoreError> {
        if !chat::valid_session_id(&handle) { return Err(CoreError::invalid_params("Invalid chat handle")); }
        if let Some(owner) = owner {
            if self.0.get(&handle).is_some_and(|s| s.events.is_closed() && s.events.is_empty()) {
                self.0.remove(&handle);
            }
            if let Some(s) = self.0.get_mut(&handle) {
                let live = s.owner.as_ref().and_then(std::sync::Weak::upgrade);
                if live.as_ref().is_some_and(|other| !Arc::ptr_eq(other, owner)) {
                    return Err(CoreError::new(ErrorCode::Conflict, "Chat attached in another client"));
                }
                if let ChatAction::Open { agent, .. } = &action {
                    if agent != &s.agent {
                        return Err(CoreError::new(ErrorCode::Conflict, "Chat agent changed"));
                    }
                    s.owner = Some(Arc::downgrade(owner));
                    s.replay = s.ready.iter().chain(&s.approvals).cloned().collect();
                    return Ok(s.read_hosted());
                }
                if live.is_none() {
                    return Err(CoreError::new(ErrorCode::Conflict, "Reattach the chat before use"));
                }
            }
        }
        if let ChatAction::Open{agent,resume} = action {
            self.0.retain(|_,s| !s.events.is_closed() || s.last_contact.lock().unwrap_or_else(|e|e.into_inner()).elapsed() < Duration::from_secs(180));
            if self.0.contains_key(&handle) || self.0.len() >= 32 {
                return Err(CoreError::new(ErrorCode::Conflict,"Chat already open or too many conversations"));
            }
            // A dedicated host uses workspace retention rather than the
            // legacy three-minute polling lease.
            let mut session = Session::open(root.to_path_buf(), &agent, resume, owner.is_none())?;
            session.owner = owner.map(Arc::downgrade);
            self.0.insert(handle, session);
            return Ok(ChatReply::default());
        }
        if matches!(action,ChatAction::Close) {
            self.0.remove(&handle);
            return Ok(ChatReply {closed:true,..Default::default()});
        }
        let session = self.0.get_mut(&handle).ok_or_else(||CoreError::new(ErrorCode::NotFound,"Conversation closed"))?;
        if let ChatAction::Send{input} = action {
            let answer = match &input {
                ChatInput::Permission {ticket,..} => Some(Some(*ticket)),
                ChatInput::Cancel => Some(None),
                _ => None,
            };
            session.send(input)?;
            if let Some(answer) = answer {
                let keep = |event: &ChatEvent| !matches!(event, ChatEvent::Permission {ticket,..}
                    if answer.is_none_or(|id| *ticket == id));
                session.approvals.retain(keep);
                session.replay.retain(keep);
            }
        }
        let reply = session.read_hosted();
        if reply.closed { self.0.remove(&handle); }
        Ok(reply)
    }
}
