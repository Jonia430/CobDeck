//! Native conversation panes. Each one owns its own composer, transcript,
//! transport and permission queue, independent of terminal focus and layout.
mod transport;
mod view;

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
use crate::pane_dock::{PaneDragSource, PaneZoomControl};
use crate::terminal_pane::PaneStatus;
use crate::{prefs, runtime};

pub(crate) enum ChatPaneEvent {
    Changed,
    Finished,
    Terminal { title: String, command: String },
    Split,
    Review,
    Diff { path: String, staged: bool },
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
    visible: bool,
    unread: bool,
    branch: SharedString,
    files: Vec<(String,bool)>,
    pub(crate) drag: Option<PaneDragSource>,
    pub(crate) zoom: Option<PaneZoomControl>,
    pub(crate) zoomed: bool,
    saves: async_channel::Sender<Vec<u8>>,
}

impl EventEmitter<ChatPaneEvent> for ChatPane {}

impl ChatPane {
    #[cfg(test)]
    pub(crate) fn draft(&self, cx: &App) -> String { self.input.read(cx).value().to_string() }
    pub(crate) fn new(backend:Backend, workspace:String, saved:Option<ChatRecord>, window:&mut Window, cx:&mut Context<Self>) -> Self {
        let catalog=builtin_catalog();
        let record=saved.filter(|s| uuid::Uuid::parse_str(&s.history_id).is_ok() &&
            catalog.iter().any(|agent| agent.id == s.agent) &&
            s.session.as_deref().is_none_or(chat::valid_session_id)).unwrap_or_else(||ChatRecord{
                agent:"codex".into(),session:None,history_id:uuid::Uuid::new_v4().to_string()
            });
        let root=match &backend {
            Backend::Local(fs)=>fs.root().to_string_lossy().into_owned(),
            Backend::Server(fs)=>fs.root().to_owned(),
        };
        let history_path=prefs::state_dir().join("chats").join(format!("{}.json",record.history_id));
        let turns=std::fs::metadata(&history_path).ok().filter(|m|m.len()<=4*1024*1024)
            .and_then(|_|std::fs::read(&history_path).ok())
            .and_then(|bytes|serde_json::from_slice::<History>(&bytes).ok())
            .filter(|h|h.workspace==workspace && h.root==root && h.agent==record.agent)
            .map(|h|h.turns).unwrap_or_default();
        // Serialize writes so an earlier snapshot cannot replace the final one.
        let (saves,rx)=async_channel::unbounded::<Vec<u8>>();
        runtime::runtime().spawn(async move {
            while let Ok(mut bytes)=rx.recv().await {
                while let Ok(next)=rx.try_recv() { bytes=next; }
                let path=history_path.clone();
                let _=tokio::task::spawn_blocking(move || {
                    if let Some(dir)=path.parent() {let _=std::fs::create_dir_all(dir);}
                    if let Err(error)=cob_persist::write_atomic(&path,&bytes){ log::warn!("chat history: {error}"); }
                }).await;
            }
        });
        let input=cx.new(|cx| TextareaState::new(window,cx)
            .auto_grow(2,8).submit_on_enter(true)
            .placeholder(tr("输入任务，或从文件树拖入路径…")));
        let sub=cx.subscribe_in(&input,window,|this,_,event:&InputEvent,window,cx|{
            match event {
                InputEvent::PressEnter{shift:false,..}=>this.submit(window,cx),
                InputEvent::Change=>cx.notify(),
                _=>{}
            }
        });
        let scan=backend.clone();
        let (tx,rx)=async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let found:HashSet<String>=match scan {
                Backend::Local(_)=>tokio::task::spawn_blocking(||builtin_catalog().into_iter()
                    .filter(|agent| chat::executable(agent,chat::driver(&agent.id).is_some()).is_some())
                    .map(|a|a.id).collect()).await.unwrap_or_default(),
                Backend::Server(fs)=>fs.client().agent_discover().await.ok().into_iter()
                    .flat_map(|result|result.agents).filter(|a|a.installed).map(|a|a.id).collect(),
            };
            let _=tx.send(found).await;
        });
        cx.spawn(async move |this,cx| {
            if let Ok(found)=rx.recv().await {
                let _=this.update(cx,|this,cx|{
                    this.installed=found;
                    this.catalog.sort_by_key(|agent|(!this.installed.contains(&agent.id),chat::driver(&agent.id).is_none()));
                    cx.notify();
                });
            }
        }).detach();
        let scroll=ScrollHandle::new();
        scroll.scroll_to_bottom();
        Self {
            backend, workspace, root, record, catalog, installed:HashSet::new(),turns,input,_input_sub:sub,scroll,
            commands:None,generation:0,busy_since:None,stopping:false,approvals:VecDeque::new(),
            error:None,model:None,models:vec![],visible:false,unread:false,branch:"".into(),files:vec![],
            drag:None,zoom:None,zoomed:false,saves,
        }
    }

    fn agent(&self) -> &AgentDefinition {
        self.catalog.iter().find(|a|a.id==self.record.agent).expect("validated agent")
    }

    pub(crate) fn title(&self) -> SharedString {
        self.agent().name.clone().into()
    }

    pub(crate) fn topic(&self) -> String {
        self.turns.first().and_then(|t|t.prompt.lines().next()).map(|line|line.chars().take(38).collect())
            .unwrap_or_else(||self.agent().name.clone())
    }

    pub(crate) fn record(&self) -> ChatRecord { self.record.clone() }
    pub(crate) fn running(&self) -> bool { self.busy_since.is_some() }
    pub(crate) fn accepts_review(&self) -> bool { chat::driver(&self.record.agent).is_some() }

    pub(crate) fn status(&self)->PaneStatus {
        let status=if !self.approvals.is_empty() { SessionStatus::Waiting }
            else if self.error.is_some(){ SessionStatus::Error }
            else if self.running(){ SessionStatus::Working } else {SessionStatus::Idle};
        PaneStatus{status, agent:Some(self.title()),agent_id:Some(self.record.agent.clone().into()),
            visible:self.visible,finished_unread:self.unread}
    }

    pub(crate) fn set_visible(&mut self, visible:bool) {
        self.visible=visible;
        if visible {self.unread=false;}
    }

    pub(crate) fn set_git(&mut self, branch:SharedString,files:Vec<(String,bool)>,cx:&mut Context<Self>) {
        if self.branch!=branch || self.files!=files {
            self.branch=branch;
            self.files=files;
            cx.notify();
        }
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
        struct Snapshot<'a> { workspace:&'a str,root:&'a str,agent:&'a str,turns:&'a [Turn] }
        let mut size=0;
        let count=self.turns.iter().rev().take_while(|t|{
            size+=t.prompt.len()+t.reply.len()+t.activities.iter().map(String::len).sum::<usize>();
            size<=2*1024*1024
        }).count();
        if let Ok(bytes)=serde_json::to_vec(&Snapshot{workspace:&self.workspace, root:&self.root,agent:&self.record.agent,
            turns:&self.turns[self.turns.len()-count..]}) {
            let _=self.saves.try_send(bytes);
        }
    }

    fn ensure_connected(&mut self,cx:&mut Context<Self>) {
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
                    this.commands=None;
                    if this.running() {this.fail(tr("Agent 连接已中断"),cx);}
                }
            });
        }).detach();
    }

    fn submit(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        if self.running() || !self.accepts_review() {return;}
        let text=self.input.read(cx).value().to_string();
        if text.trim().is_empty() {return;}
        if text.len()>MAX_PROMPT_BYTES {
            self.error=Some(tr("消息长度超过 256 KiB"));
            cx.notify();
            return;
        }
        self.ensure_connected(cx);
        if !self.command(ChatInput::Prompt{text:text.clone()},cx) {return;}
        self.turns.push(Turn{prompt:text,interrupted:true,..Default::default()});
        self.busy_since=Some(Instant::now());
        self.error=None;
        self.input.update(cx,|input,cx|input.set_value("",window,cx));
        self.scroll.scroll_to_bottom();
        self.focus(window,cx);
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
        self.approvals.clear();
    }

    fn fail(&mut self,message:String,cx:&mut Context<Self>) {
        self.disconnect();
        self.error=Some(if message.is_empty(){tr("Agent 连接已中断")}else{message});
        self.finish(true,cx);
    }

    fn finish(&mut self,cancelled:bool,cx:&mut Context<Self>) {
        if self.busy_since.take().is_some() {
            if let Some(turn)=self.turns.last_mut(){turn.interrupted=cancelled;}
            self.unread=!self.visible;
            self.save();
        }
        self.stopping=false;
        self.approvals.clear();
        cx.emit(ChatPaneEvent::Finished);
        cx.notify();
    }

    fn receive(&mut self,event:ChatEvent,cx:&mut Context<Self>) {
        match event {
            ChatEvent::Ready{session,model}=>{
                self.record.session=session;
                self.model=model;
                cx.emit(ChatPaneEvent::Changed);
            }
            ChatEvent::Models{choices}=>self.models=choices,
            ChatEvent::Text{text}=>if let Some(turn)=self.turns.last_mut(){
                if turn.reply.len() < 1024*1024 { turn.reply.push_str(&text); }
            },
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

    fn launch_terminal(&self,cx:&mut Context<Self>) {
        let fork=self.fork_id();
        if let Some(command)=chat::terminal_command(self.agent(),fork) {
            cx.emit(ChatPaneEvent::Terminal{title:self.agent().name.clone(),command});
        }
    }

    fn fork_id(&self) -> Option<&str> {
        self.record.session.as_deref().filter(|_|matches!(self.record.agent.as_str(),"claude"|"codex"))
    }
}
