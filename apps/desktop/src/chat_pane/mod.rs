//! Native conversation panes. Each one owns its own composer, transcript,
//! transport and permission queue, independent of terminal focus and layout.
mod attachments;
mod completion;
mod commands;
mod usage;
mod transport;
use gpui_kit::component::input::InputState;
use attachments::Attachment;
mod view;
use gpui_kit::component::slider::{SliderEvent, SliderState};

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

use cob_agent::{AgentDefinition, SessionStatus, builtin_catalog, chat};
use cob_server_protocol::{ChatEvent, ChatInput, ChatModel, ChatRecord, MAX_PROMPT_BYTES};
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, EventEmitter, Focusable as _, ScrollHandle, SharedString, Subscription, Window};
use serde::{Deserialize,Serialize};

use crate::backend::Backend;
use crate::i18n::tr;
use crate::pane_dock::{PaneDragSource, PaneHeaderControls};
use crate::terminal_pane::PaneStatus;
use crate::{prefs, runtime};

enum Notice {
    Status,
    Usage,
    Message(String),
}

pub(crate) enum ChatPaneEvent {
    Changed,
    Finished,
    Terminal { title: String, command: String },
    NewTerminal,
    Split,
    Switch(ChatRecord),

}

#[derive(Serialize,Deserialize,Default)]
struct Turn {
    prompt: String,
    reply: String,
    activities: Vec<String>,
    #[serde(default)]
    interrupted: bool,
    #[serde(skip)]
    expanded: bool,
}

#[derive(Serialize,Deserialize)]
struct History {
    workspace: String,
    root: String,
    agent: String,
    #[serde(default)]
    session: Option<String>,
    turns: Vec<Turn>,
}

struct Approval {
    ticket: u64,
    title: String,
    detail: String,
    can_allow: bool,
}

pub(crate) struct ChatPane {
    backend: Backend,
    workspace: String,
    root: String,
    record: ChatRecord,
    catalog: Vec<AgentDefinition>,
    installed: HashSet<String>,
    scanning: bool,
    preserve_agent: bool,
    restored_session: bool,
    turns: Vec<Turn>,
    input: Entity<TextareaState>,
    _input_sub: Subscription,
    scroll: ScrollHandle,
    commands: Option<async_channel::Sender<ChatInput>>,
    generation: u64,
    busy_since: Option<Instant>,
    stopping: bool,
    approvals: VecDeque<Approval>,
    error: Option<String>,
    model: Option<String>,
    models: Vec<ChatModel>,
    pub(crate) picker: bool,
    search: Entity<InputState>,
    _search_sub: Subscription,
    effort: Option<String>,
    pub(crate) effort_slider: Entity<SliderState>,
    _effort_sub: Subscription,
    slider_model: Option<String>,
    preview_effort: Option<String>,
    suggestions: Vec<cob_server_protocol::CommandInfo>,
    completion: completion::Completion,
    sessions: commands::Sessions,
    notice: Option<Notice>,
    account: Option<cob_server_protocol::ChatAccountUsage>,
    usage: Option<(u64,u64)>,
    permissions: completion::Permissions,
    ready: bool,
    attachments: Vec<Attachment>,
    processing: usize,
    visible: bool,
    unread: bool,
    branch: SharedString,

    pub(crate) drag: Option<PaneDragSource>,
    pub(crate) controls: Option<PaneHeaderControls>,
    pub(crate) zoomed: bool,
    saves: async_channel::Sender<Vec<u8>>,
}

impl EventEmitter<ChatPaneEvent> for ChatPane {}

pub(crate) fn remote_agent_available(entry: &cob_server_protocol::AgentDiscoveryEntry) -> bool {
    // The registry also recognizes dsh-tui as a process alias. Only the
    // separate dsh executable can launch this agent's ACP session.
    entry.installed
        && !(entry.id == "dsh"
            && entry.path.as_deref().is_some_and(|path| {
                path.rsplit(['/', '\\'])
                    .next()
                    .and_then(|name| name.split('.').next())
                    .is_some_and(|bin| bin.eq_ignore_ascii_case("dsh-tui"))
            }))
}

fn initial_agent<'a>(
    catalog: &'a [AgentDefinition],
    installed: &HashSet<String>,
    preference: &str,
) -> Option<&'a str> {
    let usable = |agent: &&AgentDefinition| agent.enabled && installed.contains(&agent.id);
    let native = |agent: &&AgentDefinition| usable(agent) && chat::driver(&agent.id).is_some();
    catalog
        .iter()
        .find(|agent| native(agent) && agent.id == preference)
        .or_else(|| catalog.iter().find(native))
        .or_else(|| catalog.iter().find(usable))
        .map(|agent| agent.id.as_str())
}

impl ChatPane {
    pub(crate) fn new(
        backend: Backend,
        workspace: String,
        saved: Option<ChatRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let catalog = builtin_catalog();
        let saved = saved.filter(|s| {
            uuid::Uuid::parse_str(&s.history_id).is_ok()
                && catalog.iter().any(|agent| agent.id == s.agent)
                && s.session.as_deref().is_none_or(chat::valid_session_id)
        });
        let preserve_agent = saved.is_some();
        let record = saved.unwrap_or_else(|| ChatRecord {
            agent: catalog[0].id.clone(),
            session: None,
            title: None,
            history_id: uuid::Uuid::new_v4().to_string(),
        });
        let root = match &backend {
            Backend::Local(fs) => fs.root().to_string_lossy().into_owned(),
            Backend::Server(fs) => fs.root().to_owned(),
        };
        let history_path = prefs::state_dir()
            .join("chats")
            .join(format!("{}.json", record.history_id));
        let turns = std::fs::metadata(&history_path)
            .ok()
            .filter(|m| m.len() <= 4 * 1024 * 1024)
            .and_then(|_| std::fs::read(&history_path).ok())
            .and_then(|bytes| serde_json::from_slice::<History>(&bytes).ok())
            .filter(|h| h.workspace == workspace && h.root == root && h.agent == record.agent)
            .map(|h| h.turns)
            .unwrap_or_default();
        // Serialize writes so an earlier snapshot cannot replace the final one.
        let (saves, rx) = async_channel::unbounded::<Vec<u8>>();
        runtime::runtime().spawn(async move {
            while let Ok(mut bytes) = rx.recv().await {
                while let Ok(next) = rx.try_recv() {
                    bytes = next;
                }
                let path = history_path.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Some(dir) = path.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    if let Err(error) = cob_persist::write_atomic(&path, &bytes) {
                        log::warn!("chat history: {error}");
                    }
                })
                .await;
            }
        });
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(true)
                .placeholder(tr("输入任务，/ 查看命令，粘贴图片或拖入文件…"))
        });
        let sub =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { shift: false, .. } => {
                        if !this.accept_selected(window,cx){this.submit(window, cx);}
                    },
                    InputEvent::Change => this.update_completion(cx),
                    _ => {}
                },
            );
        let scroll = ScrollHandle::new();
        scroll.scroll_to_bottom();
        let search=cx.new(|cx|InputState::new(window,cx).placeholder(tr("搜索模型和 Agent…")));
        let search_sub=cx.subscribe(&search,|_,_,_:&InputEvent,cx|cx.notify());
        let effort_slider = cx.new(|_| SliderState::new().min(0.).max(1.).step(1.));
        let effort_sub = cx.subscribe(&effort_slider, |this, _, event: &SliderEvent, cx| {
            if !this.picker || this.running() || this.slider_model != this.model {
                return;
            }
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            let Some(level) = this.effort_levels().get(value.end().round() as usize).cloned() else {
                return;
            };
            match event {
                SliderEvent::Change(_) => this.preview_effort = Some(level),
                SliderEvent::Release(_) => {
                    this.preview_effort = None;
                    if this.effort.as_ref() != Some(&level)
                        && this.command(ChatInput::Effort { level: level.clone() }, cx)
                    {
                        this.effort = Some(level);
                    }
                }
            }
            cx.notify();
        });
        let mut pane = Self {
            effort_slider, _effort_sub: effort_sub, slider_model: None, preview_effort: None,
            picker:false, search, _search_sub:search_sub, effort:None, suggestions:vec![], attachments:vec![], processing:0,
            backend,
            workspace,
            root,
            restored_session:record.session.is_some(),
            record,
            catalog,
            installed: HashSet::new(),
            turns,
            input,
            _input_sub: sub,
            scroll,
            scanning: false,
            preserve_agent,
            commands: None,
            generation: 0,
            busy_since: None,
            stopping: false,
            approvals: VecDeque::new(),
            error: None,
            model: None,
            models: vec![],
            visible: false,
            unread: false,
            branch: "".into(),
            sessions:Default::default(), notice:None, usage:None, account:None,
            completion:Default::default(), permissions:Default::default(), ready:false,
            drag: None,
            controls: None,
            zoomed: false,
            saves,
        };
        if pane.restored_session && !pane.turns.is_empty(){pane.save();}
        pane.discover(cx);
        pane
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let scan = self.backend.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let found: HashSet<String> = match scan {
                Backend::Local(_) => tokio::task::spawn_blocking(|| {
                    chat::discover_launchers()
                        .into_iter()
                        .filter(|view| view.installed && view.enabled())
                        .map(|view| view.agent.definition.id)
                        .collect()
                })
                .await
                .unwrap_or_default(),
                Backend::Server(fs) => fs
                    .client()
                    .agent_discover_for_chat()
                    .await
                    .ok()
                    .into_iter()
                    .flat_map(|result| result.agents)
                    .filter(remote_agent_available)
                    .map(|a| a.id)
                    .collect(),
            };
            let _ = tx.send(found).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(found) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if !this.scanning {return;}
                    this.scanning = false;
                    this.installed = found;
                    let keep = this.preserve_agent && this.installed.contains(&this.record.agent);
                    if !keep
                        && !this.locked()
                        && let Some(id) = initial_agent(
                            &this.catalog,
                            &this.installed,
                            &cx.global::<prefs::Prefs>().default_chat_agent,
                        )
                    {
                        this.record.agent = id.to_owned();
                    }
                    if this.picker && this.can_chat(){this.ensure_connected(cx);}
                    cx.emit(ChatPaneEvent::Changed);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn locked(&self) -> bool {
        self.running() || self.record.session.is_some() || !self.turns.is_empty()
    }

    fn available(&self) -> bool {
        self.installed.contains(&self.record.agent)
    }

    fn agent(&self) -> &AgentDefinition {
        self.catalog
            .iter()
            .find(|a| a.id == self.record.agent)
            .expect("validated agent")
    }

    pub(crate) fn title(&self) -> SharedString {
        if !self.locked() && !self.available() {
            return tr("Agent 对话").into();
        }
        self.agent().name.clone().into()
    }

    pub(crate) fn topic(&self) -> String {
        self.record.title.clone()
            .or_else(|| self.turns.first().map(|turn| chat::prompt_title(&turn.prompt)))
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| self.title().to_string())
    }

    pub(crate) fn set_session_title(&mut self, title: String, cx: &mut Context<Self>) {
        if self.record.title.as_ref() != Some(&title) {
            self.record.title = Some(title);
            cx.emit(ChatPaneEvent::Changed);
            cx.notify();
        }
    }

    pub(crate) fn record(&self) -> ChatRecord {
        self.record.clone()
    }
    pub(crate) fn running(&self) -> bool {
        self.busy_since.is_some()
    }
    /// Whether closing this pane would discard a real conversation. A fresh
    /// chat tab that has not been used yet can close without confirmation.
    pub(crate) fn has_conversation(&self) -> bool {
        self.running() || self.restored_session || !self.turns.is_empty()
    }
    fn effort_levels(&self) -> &[String] {
        self.models.iter().find(|m| Some(&m.id) == self.model.as_ref())
            .map_or(&[], |m| m.efforts.as_slice())
    }

    fn can_chat(&self) -> bool {
        self.available() && chat::driver(&self.record.agent).is_some()
    }

    pub(crate) fn status(&self) -> PaneStatus {
        let status = if !self.approvals.is_empty() {
            SessionStatus::Waiting
        } else if self.error.is_some() {
            SessionStatus::Error
        } else if self.running() {
            SessionStatus::Working
        } else {
            SessionStatus::Idle
        };
        PaneStatus {
            status,
            agent: Some(self.title()),
            agent_id: (self.locked() || self.available()).then(|| self.record.agent.clone().into()),
            visible: self.visible,
            finished_unread: self.unread,
        }
    }

    pub(crate) fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible && !self.visible {
            self.unread = false;
            self.scroll.scroll_to_bottom();
            cx.notify();
        }
        self.visible = visible;
    }

    pub(crate) fn set_git(&mut self, branch:SharedString,cx:&mut Context<Self>) {
        if self.branch!=branch {
            self.branch=branch;

            cx.notify();
        }
    }

    pub(crate) fn command_target(&self) -> crate::quick_commands::Target {
        crate::quick_commands::Target::new(&self.input, |input| input.is_editable())
    }

    pub(crate) fn focus(&self,window:&mut Window,cx:&mut App) {
        self.input.read(cx).focus_handle(cx).focus(window,cx);
    }

    pub(crate) fn append_draft(&self, text:&str,window:&mut Window,cx:&mut App) {
        self.input.update(cx,|input,cx|{
            let mut draft=input.value().to_string();
            if !draft.is_empty() && !draft.ends_with('\n') {draft.push('\n');}
            draft.push_str(text);
            input.set_value(draft,window,cx);
        });
        self.focus(window,cx);
    }

    fn save(&self) {
        // Persist only the local transcript. Authentication, permissions and
        // pending input do not belong in layout snapshots or the history file.
        #[derive(Serialize)]
        struct Snapshot<'a> { workspace:&'a str,root:&'a str,agent:&'a str,session:&'a Option<String>,turns:&'a [Turn] }
        let mut size=0;
        let count=self.turns.iter().rev().take_while(|t|{
            size+=t.prompt.len()+t.reply.len()+t.activities.iter().map(String::len).sum::<usize>();
            size<=2*1024*1024
        }).count();
        if let Ok(bytes)=serde_json::to_vec(&Snapshot{workspace:&self.workspace, root:&self.root,agent:&self.record.agent,session:&self.record.session,
            turns:&self.turns[self.turns.len()-count..]}) {
            let _=self.saves.try_send(bytes);
        }
    }

    pub(super) fn choose_agent(&mut self, id: String, cx: &mut Context<Self>) {
        if self.running(){return;}
        if self.record.agent == id && self.available() {
            if self.can_chat(){self.ensure_connected(cx);}
            return;
        }
        if !self.turns.is_empty() || self.restored_session {
            self.picker = false;
            self.open_session(id,None,None,cx);
        } else {
            self.disconnect();
            self.record.session = None;
            self.record.title = None;
            self.record.agent = id;
            self.preserve_agent = true;
            self.error = None;
            if self.can_chat() {
                self.ensure_connected(cx);
            }
            cx.emit(ChatPaneEvent::Changed);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn mock_event(&mut self, event: ChatEvent, cx: &mut Context<Self>) {
        self.receive(event, cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn mock_transcript(&mut self, cx: &mut Context<Self>) -> ScrollHandle {
        self.turns = (0..30).map(|index| Turn {
            prompt: format!("prompt {index}"),
            ..Default::default()
        }).collect();
        cx.notify();
        self.scroll.clone()
    }

    #[cfg(test)]
    pub(crate) fn mock_approval(&mut self, cx: &mut Context<Self>) -> async_channel::Receiver<ChatInput> {
        let commands = self.mock_picker(cx);
        self.receive(ChatEvent::Permission {
            ticket: 42,
            title: "Run command".into(),
            detail: "echo a long command ".repeat(2500),
            can_allow: true,
        }, cx);
        commands
    }

    #[cfg(test)]
    pub(crate) fn mock_picker(
        &mut self,
        cx: &mut Context<Self>,
    ) -> async_channel::Receiver<ChatInput> {
        let (tx, rx) = async_channel::bounded(8);
        self.commands = Some(tx);
        self.suggestions = ["$alpha", "$beta"].into_iter().map(|name| cob_server_protocol::CommandInfo {
            name: name.into(), hint: String::new(), description: "Skill".into(),
        }).collect();
        self.scanning = false;
        self.record.agent = "codex".into();
        self.preserve_agent = true;
        self.installed.insert(self.record.agent.clone());
        self.model = Some("demo".into());
        self.models = vec![ChatModel {
            id: "demo".into(),
            name: "Demo".into(),
            efforts: vec!["low".into(), "medium".into(), "high".into()],
        }];
        cx.notify();
        rx
    }

    pub(crate) fn ensure_connected(&mut self,cx:&mut Context<Self>) {
        if self.commands.is_some() {return;}
        self.generation=self.generation.wrapping_add(1);
        let generation=self.generation;
        let (commands,events)=transport::connect(self.backend.clone(),self.record.clone());
        self.commands=Some(commands);
        cx.spawn(async move |this,cx| {
            while let Ok(first)=events.recv().await {
                let mut batch=vec![first];
                while batch.len()<64 {
                    let Ok(next)=events.try_recv() else {break};
                    batch.push(next);
                }
                if this.update(cx,|this,cx|{
                    if this.generation!=generation {return false;}
                    let follow=this.scroll.max_offset().y+this.scroll.offset().y<gpui_kit::px(48.);
                    for event in batch { this.receive(event,cx); }
                    if follow {this.scroll.scroll_to_bottom();}
                    cx.notify();
                    true
                }).ok()!=Some(true) {return;}
            }
            let _=this.update(cx,|this,cx| {
                if this.generation==generation {
                    this.disconnect();
                    cx.notify();
                    if this.running() {this.fail(tr("Agent 连接已中断"),cx);}
                }
            });
        }).detach();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_chat() || self.processing > 0 {
            return;
        }
        let draft = self.input.read(cx).value().to_string();
        if self.run_builtin(draft.trim(), window, cx) || self.running() || self.permissions.pending {
            return;
        }
        let text = self.composed_text(cx);
        if text.trim().is_empty() {
            return;
        }
        self.notice = None;
        if text.len() > MAX_PROMPT_BYTES {
            self.error = Some(tr("消息长度超过 256 KiB"));
            cx.notify();
            return;
        }
        self.ensure_connected(cx);
        let images: Vec<_> = self
            .attachments
            .iter()
            .filter_map(|a| a.image.clone())
            .collect();
        let prompt = if images.is_empty() {
            ChatInput::Prompt { text: text.clone() }
        } else {
            ChatInput::WithImages {
                text: text.clone(),
                images,
            }
        };
        if !self.command(prompt, cx) {
            return;
        }
        self.attachments.clear();
        self.completion.close();
        self.picker = false;
        self.turns.push(Turn {
            prompt: text,
            interrupted: true,
            ..Default::default()
        });
        self.busy_since = Some(Instant::now());
        self.error = None;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.scroll.scroll_to_bottom();
        self.focus(window, cx);
        self.save();
        cx.emit(ChatPaneEvent::Changed);
        cx.notify();
    }

    fn command(&mut self,input:ChatInput,cx:&mut Context<Self>)->bool {
        if self.commands.as_ref().is_some_and(|tx|tx.try_send(input).is_ok()) {true}
        else {self.fail(tr("Agent 连接已中断"),cx);false}
    }

    fn stop(&mut self,cx:&mut Context<Self>) {
        if !self.running() {return;}
        if self.stopping {
            self.disconnect();
            self.finish(true,cx);
        } else if self.command(ChatInput::Cancel,cx) {
            self.stopping=true;
            self.approvals.clear();
            cx.notify();
        }
    }

    fn disconnect(&mut self) {
        self.generation=self.generation.wrapping_add(1);
        self.commands=None;
        self.models.clear();
        self.model=None;
        self.effort=None;
        self.slider_model=None;
        self.suggestions.clear();
        self.ready=false;
        self.sessions=Default::default();
        self.notice=None;
        self.usage=None;
        self.account=None;
        self.permissions=Default::default();
        self.completion.close();
        self.approvals.clear();
    }

    fn fail(&mut self,message:String,cx:&mut Context<Self>) {
        self.disconnect();
        self.error=Some(if message.is_empty(){tr("Agent 连接已中断")}else{message});
        self.finish(true,cx);
    }

    fn finish(&mut self,cancelled:bool,cx:&mut Context<Self>) {
        if self.busy_since.take().is_some() {
            if let Some(turn)=self.turns.last_mut(){
                turn.interrupted=cancelled;
                if !cancelled && turn.prompt=="/compact" && turn.reply.is_empty(){
                    turn.reply=tr("已压缩会话上下文");
                }
            }
            self.unread = !self.visible;
            self.save();
        }
        self.stopping=false;
        self.approvals.clear();
        cx.emit(ChatPaneEvent::Finished);
        cx.notify();
    }

    fn receive(&mut self,event:ChatEvent,cx:&mut Context<Self>) {
        match event {
            ChatEvent::Transcript{turns}=>{
                // Keep the richer CobDeck history when available. A queued
                // first message can already be visible during startup.
                if self.turns.len()==usize::from(self.running()) && self.restored_session{
                    self.turns.splice(..0,turns.into_iter().map(|(prompt,reply)|Turn{prompt,reply,..Default::default()}));
                    self.scroll.scroll_to_bottom();
                    self.save();
                }
            }
            ChatEvent::Sessions{items,error}=>self.session_results(items,error,cx),
            ChatEvent::Usage{input,output}=>self.usage=Some((input,output)),
            ChatEvent::AccountUsage { usage } => {
                if self.show_account() {
                    self.account = Some(usage);
                }
            }
            ChatEvent::Ready{session,model}=>{
                self.ready=true;
                if self.record.session!=session{
                    self.record.session=session;
                    if !self.turns.is_empty(){self.save();}
                }
                self.model=model;
                cx.emit(ChatPaneEvent::Changed);
            }
            ChatEvent::Commands{names,details}=>{
                self.suggestions=if details.is_empty(){names.into_iter().map(|name|cob_server_protocol::CommandInfo{name,hint:String::new(),description:String::new()}).collect()}else{details};
                self.refresh_commands();
            }
            ChatEvent::Modes{choices,current,error}=>{
                self.permissions.choices=choices;
                self.permissions.current=current;
                self.permissions.pending=false;
                if let Some(message) = error {
                    // A rejected mode change does not fail the running turn.
                    self.notice = Some(Notice::Message(message));
                }
            }
            ChatEvent::Models{choices}=>self.models=choices,
            ChatEvent::Text { text } => {
                if let Some(turn) = self.turns.last_mut()
                    && turn.reply.len() < 1024 * 1024
                {
                    turn.reply.push_str(&text);
                }
            }
            ChatEvent::Activity{title}=>if let Some(turn)=self.turns.last_mut() && turn.activities.last()!=Some(&title) {
                if turn.activities.len()>=100 {turn.activities.remove(0);}
                turn.activities.push(title);
            },
            ChatEvent::Permission{ticket,title,detail,can_allow}=>{
                self.approvals.push_back(Approval{ticket,title,detail,can_allow});
                cx.emit(ChatPaneEvent::Changed);
            }
            ChatEvent::Finished{cancelled}=>self.finish(cancelled,cx),
            ChatEvent::Error{message}=>self.fail(message,cx),
        }
    }

    fn respond(&mut self,ticket:u64,allow:bool,cx:&mut Context<Self>) {
        if self.approvals.front().is_some_and(|a|a.ticket==ticket && (!allow || a.can_allow)) {
            self.approvals.pop_front();
            self.command(ChatInput::Permission{ticket,allow},cx);
            cx.emit(ChatPaneEvent::Changed);
            cx.notify();
        }
    }

    fn launch_terminal(&self, cx: &mut Context<Self>) {
        if !self.available() {
            return;
        }
        let fork = self.fork_id();
        if let Some(command) = chat::terminal_command(self.agent(), fork) {
            cx.emit(ChatPaneEvent::Terminal {
                title: self.agent().name.clone(),
                command,
            });
        }
    }

    fn fork_id(&self) -> Option<&str> {
        self.record.session.as_deref().filter(|_|matches!(self.record.agent.as_str(),"claude"|"codex"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_chats_prefer_a_usable_default_then_catalog_order() {
        let mut catalog = builtin_catalog();
        let installed = ["gemini", "codex"]
            .map(str::to_string)
            .into_iter()
            .collect();
        assert_eq!(
            initial_agent(&catalog, &installed, "gemini"),
            Some("gemini")
        );
        assert_eq!(initial_agent(&catalog, &installed, "claude"), Some("codex"));
        assert_eq!(initial_agent(&catalog, &installed, ""), Some("codex"));
        catalog
            .iter_mut()
            .find(|agent| agent.id == "codex")
            .unwrap()
            .enabled = false;
        assert_eq!(initial_agent(&catalog, &installed, "codex"), Some("gemini"));
        assert_eq!(initial_agent(&catalog, &HashSet::new(), "claude"), None);
    }

    #[test]
    fn terminal_only_alias_does_not_select_a_missing_remote_chat_executable() {
        let mut entry = cob_server_protocol::AgentDiscoveryEntry {
            id: "dsh".into(),
            installed: true,
            version: None,
            path: Some("/usr/bin/dsh-tui".into()),
            health: cob_server_protocol::AgentHealthDto::Ok,
        };
        assert!(!remote_agent_available(&entry));
        entry.path = Some(r"C:\Tools\dsh-tui.exe".into());
        assert!(!remote_agent_available(&entry));
        entry.path = Some("/usr/bin/dsh".into());
        assert!(remote_agent_available(&entry));
    }

    #[test]
    fn chat_capable_agents_take_priority_over_terminal_only_entries() {
        let catalog = builtin_catalog();
        let cli = &catalog
            .iter()
            .find(|a| a.enabled && chat::driver(&a.id).is_none())
            .unwrap()
            .id;
        let mut installed = HashSet::from([cli.clone()]);
        assert_eq!(initial_agent(&catalog, &installed, ""), Some(cli.as_str()));
        installed.insert("codex".into());
        assert_eq!(initial_agent(&catalog, &installed, cli), Some("codex"));
    }
}
