//! Stdio protocol state for a single conversation. Exactly one prompt can be
//! in flight. Requests from an agent have a separate id space from our own.
mod account;

use std::collections::HashMap;

use cob_agent::chat::{Driver, valid_session_id};
use cob_server_protocol::{ChatEvent as Event, ChatInput, ChatModel, ChatMode, CommandInfo, MAX_PROMPT_BYTES};
use serde_json::{Value, json};

pub(super) enum Output {
    Write(Value),
    Emit(Event),
}

struct Permission {
    allow: Option<Value>,
    deny: Value,
}

pub(super) struct Protocol {
    driver: Driver,
    cwd: String,
    session: Option<String>,
    turn: Option<String>,
    list_pending: bool,
    account: account::Query,
    acp_list: bool,
    startup_models: Option<Value>,
    ready: bool,
    running: bool,
    cancelling: bool,
    queued: Option<(String, Vec<cob_server_protocol::ChatImage>)>,
    effort: Option<String>,
    effort_config: Option<String>,
    levels: Vec<String>,
    modes: Vec<ChatMode>,
    mode: String,
    pending_mode: Option<String>,
    mode_config: Option<String>,
    skills: HashMap<String,String>,
    streamed: bool,
    had_text: bool,
    model: Option<String>,
    models: Vec<ChatModel>,
    model_config: Option<String>,
    ticket: u64,
    permissions: HashMap<u64, Permission>,
    out: Vec<Output>,
}

fn str_at<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or_default()
}

// A single permission may contain a script plus parsed command metadata.
// Session::read ends the batch here to keep escaped replies below MAX_FRAME_BYTES.
const APPROVAL_BYTES: usize = 1024 * 1024;

fn short(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        text.to_owned()
    } else {
        format!("{}…", &text[..text.floor_char_boundary(limit)])
    }
}

fn rpc(id: impl Into<Value>, method: &str, params: Value) -> Value {
    let id = id.into();
    json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
}

fn claude_request(id: &str, request: Value) -> Value {
    json!({"type":"control_request","request_id":id,"request":request})
}

fn claude_reply(id: &Value, response: Value) -> Value {
    json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":response}})
}

impl Protocol {
    pub(super) fn new(driver: Driver, cwd: String, session: Option<String>) -> Self {
        let info = json!({"name":"cobdeck", "title":"CobDeck", "version":env!("CARGO_PKG_VERSION")});
        let init = match driver {
            Driver::Acp(_) => rpc(1, "initialize", json!({
                "protocolVersion":1, "clientInfo":info, "clientCapabilities":{}
            })),
            Driver::Codex => rpc(1, "initialize", json!({"clientInfo":info})),
            Driver::Claude => claude_request("init", json!({"subtype":"initialize","hooks":{}})),
            Driver::Pi => json!({"id":"init","type":"get_state"}),
        };
        Self {
            driver, cwd, session, turn: None, ready: false, list_pending:false, acp_list:false, startup_models:None, running: false,
            cancelling: false, queued: None, effort:None, effort_config:None, levels:vec![], skills:HashMap::new(), modes:vec![],mode:String::new(),pending_mode:None,mode_config:None, streamed: false, had_text: false,
            model: None, models: Vec::new(), model_config: None, ticket: 0,
            account: account::Query::default(),
            permissions: HashMap::new(), out: vec![Output::Write(init)],
        }
    }

    pub(super) fn initializing(&self) -> bool {
        !self.ready
    }

    pub(super) fn drain(&mut self) -> impl Iterator<Item = Output> + '_ {
        self.out.drain(..)
    }

    fn emit(&mut self, event: Event) {
        self.out.push(Output::Emit(event));
    }

    fn write(&mut self, value: Value) {
        self.out.push(Output::Write(value));
    }

    fn text(&mut self, value: &str) {
        if !self.running || value.is_empty() { return; }
        self.had_text = true;
        // Bound a single wire event even if the CLI returned a whole file.
        let mut rest = value;
        while !rest.is_empty() {
            let n = rest.floor_char_boundary(rest.len().min(32 * 1024));
            self.emit(Event::Text { text: rest[..n].to_owned() });
            rest = &rest[n..];
        }
    }

    fn activity(&mut self, title: &str) {
        if self.running && !title.is_empty() {
            self.emit(Event::Activity { title: short(title, 1024) });
        }
    }

    fn ready(&mut self, id: &str, model: &str) {
        if valid_session_id(id) {
            self.session = Some(id.to_owned());
        }
        if !model.is_empty() {
            self.model = Some(model.to_owned());
        }
        if !self.ready && matches!(self.driver,Driver::Claude|Driver::Codex) {
            self.modes=["default","acceptEdits","auto","bypassPermissions"].into_iter()
                .map(|id|ChatMode{id:id.into(),name:id.into()}).collect();
            self.mode="default".into();
            self.report_modes(None);
        }
        self.ready = true;
        self.emit(Event::Ready { session: self.session.clone(), model: self.model.clone() });
        if let Some(models)=self.startup_models.take(){
            self.models(&models,"id","displayName");
        }
        if std::mem::take(&mut self.list_pending){self.list_sessions();}
        if self.account.queued {
            self.read_account_usage();
        }
        if let Some((prompt,images)) = self.queued.take() {
            self.prompt(prompt,images);
        }
    }

    fn finish(&mut self, cancelled: bool) {
        if self.running || self.queued.is_some() {
            self.emit(Event::Finished { cancelled: cancelled || self.cancelling });
        }
        self.queued = None;
        self.turn = None;
        self.permissions.clear();
        self.running = false;
        self.cancelling = false;
    }

    fn commands(&mut self, list: &Value) {
        let Some(items) = list.as_array() else { return };
        let details:Vec<_>=items.iter().filter_map(|c|{
            let name=c.as_str().or_else(||c["name"].as_str())?.trim_start_matches('/');
            if name.is_empty() || name.len()>128 || name.contains(char::is_whitespace){return None;}
            let hint=c["argumentHint"].as_str().or_else(||c["argument_hint"].as_str())
                .or_else(||c.pointer("/input/hint").and_then(Value::as_str)).unwrap_or_default();
            Some(CommandInfo{name:format!("/{name}"),hint:short(hint,128),description:short(str_at(c,"/description"),512)})
        }).take(500).collect();
        self.emit(Event::Commands { names:details.iter().map(|c|c.name.clone()).collect(),details });
    }

    fn report_modes(&mut self,error:Option<String>){
        self.emit(Event::Modes{choices:self.modes.clone(),current:self.mode.clone(),error});
    }

    // ACP clients may expose both a workflow mode and a separate permission select.
    fn read_mode_config(&mut self, data: &Value) -> bool {
        let Some(items) = data["configOptions"].as_array() else { return false };
        let candidates = items.iter().filter_map(|item| {
            let id = item["id"].as_str()?;
            if id.is_empty() || id.len() > 128 || item["type"].as_str().is_some_and(|t| t != "select") {
                return None;
            }
            let priority = match str_at(item, "/category") {
                "permissions" | "permission" | "_permission" => 0,
                "" if matches!(id, "permissionMode" | "allow_all" | "approval_mode") => 1,
                "mode" => 2,
                "" if id == "mode" => 3,
                _ => return None,
            };
            let current = item["currentValue"].as_str()?;
            let mut choices = Vec::new();
            for choice in item["options"].as_array()?.iter().flat_map(|v| {
                v["options"].as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(v))
            }) {
                let Some(value) = choice["value"].as_str() else { continue };
                if value.is_empty() || value.len() > 128 || choices.iter().any(|m: &ChatMode| m.id == value) {
                    continue;
                }
                let name = choice["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(value);
                choices.push(ChatMode { id: value.into(), name: short(name, 100) });
                if choices.len() == 50 { break; }
            }
            choices.iter().any(|m| m.id == current).then_some((priority, id, current, choices))
        });
        let Some((_, id, current, choices)) = candidates.min_by_key(|c| c.0) else { return false };
        self.mode_config = Some(id.into());
        self.modes = choices;
        self.mode = current.into();
        true
    }

    fn mode_response(&mut self,error:Option<String>){
        if let Some(mode)=self.pending_mode.take(){
            if error.is_none(){self.mode=mode;}
            self.report_modes(error);
        }
    }

    fn set_mode(&mut self,id:String){
        if self.pending_mode.is_some() {
            // The outstanding control response will publish the authoritative mode.
            return;
        }
        if !self.ready || self.cancelling || !self.modes.iter().any(|m|m.id==id){
            self.report_modes(Some("Unavailable permission mode".into()));
            return;
        }
        self.pending_mode=Some(id.clone());
        match self.driver{
            // Codex binds sandboxPolicy and approvalPolicy at turn/start.
            // Never answer a pending approval just because the mode changed.
            Driver::Codex=>self.mode_response(None),
            Driver::Claude=>self.write(claude_request("mode",json!({"subtype":"set_permission_mode","mode":id}))),
            Driver::Acp(_) if self.mode_config.is_some() => self.write(rpc(9, "session/set_config_option",
                json!({"sessionId":self.session,"configId":self.mode_config,"value":id}))),
            Driver::Acp(_)=>self.write(rpc(9,"session/set_mode",json!({"sessionId":self.session,"modeId":id}))),
            Driver::Pi=>unreachable!(),
        }
    }

    fn list_sessions(&mut self) {
        if !self.ready {self.list_pending=true;return;}
        match self.driver {
            Driver::Claude=>self.emit(Event::Sessions{items:super::sessions::claude(&self.cwd),error:None}),
            Driver::Codex=>self.write(rpc(10,"thread/list",json!({"cwd":self.cwd,"limit":100,"sortKey":"updated_at","modelProviders":[]}))),
            Driver::Acp(_) if self.acp_list=>self.write(rpc(10,"session/list",json!({"cwd":self.cwd}))),
            _=>self.emit(Event::Sessions{items:vec![],error:None}),
        }
    }

    fn models(&mut self, list: &Value, key: &str, label: &str) {
        let Some(list) = list.as_array() else { return };
        let choices: Vec<_> = list
            .iter()
            .flat_map(|entry|entry["options"].as_array().map(Vec::as_slice).unwrap_or_else(||std::slice::from_ref(entry)))
            .filter_map(|item| {
                let id = item[key].as_str()?;
                if id.is_empty() || id.len() > 256 {
                    return None;
                }
                let levels = item["supportedReasoningEfforts"]
                    .as_array()
                    .or_else(|| item["supportedEffortLevels"].as_array());
                let efforts = levels
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|v| v.as_str().or_else(|| v["reasoningEffort"].as_str()))
                            .filter(|s| !s.is_empty() && s.len() <= 32)
                            .take(12)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_else(|| self.levels.clone());
                Some(ChatModel {
                    efforts,
                    id: id.into(),
                    name: short(item[label].as_str().unwrap_or(id), 150),
                })
            })
            .take(300)
            .collect();
        if !choices.is_empty() {
            self.models = choices.clone();
            self.emit(Event::Models { choices });
        }
    }

    pub(super) fn input(&mut self, input: ChatInput) -> Result<(), String> {
        match input {
            ChatInput::ListSessions=>self.list_sessions(),
            ChatInput::AccountUsage => self.read_account_usage(),
            ChatInput::Compact=>{
                if !self.ready || self.running {return Err("Agent not ready".into());}
                match self.driver {
                    Driver::Codex=>self.write(rpc(11,"thread/compact/start",json!({"threadId":self.session}))),
                    Driver::Pi=>self.write(json!({"type":"compact"})),
                    Driver::Claude=>self.prompt("/compact".into(),vec![]),
                    _=>return Err("Compaction unavailable".into()),
                }
                self.running=true;
            }
            ChatInput::SetMode{id}=>self.set_mode(id),
            ChatInput::Effort { level } => {
                let valid = self
                    .models
                    .iter()
                    .find(|m| Some(&m.id) == self.model.as_ref())
                    .map(|m| &m.efforts)
                    .unwrap_or(&self.levels);
                if self.running || !valid.contains(&level) {
                    return Err("Unavailable reasoning effort".into());
                }
                match self.driver {
                    Driver::Codex=>{},
                    Driver::Claude=>self.write(claude_request("effort",json!({"subtype":"apply_flag_settings","settings":{"effortLevel":level}}))),
                    Driver::Acp(_)=>self.write(rpc(7,"session/set_config_option",json!({"sessionId":self.session,"configId":self.effort_config,"value":level}))),
                    Driver::Pi=>self.write(json!({"type":"set_thinking_level","level":level})),
                }
                self.effort = Some(level);
            }
            ChatInput::Prompt { text } => {
                return self.input(ChatInput::WithImages {
                    text,
                    images: vec![],
                });
            }
            ChatInput::WithImages { text, images } => {
                if images.len() > 16
                    || images.iter().map(|i| i.data.len()).sum::<usize>()
                        > cob_server_protocol::MAX_CHAT_IMAGE_DATA
                    || images.iter().any(|i| {
                        !matches!(
                            i.mime.as_str(),
                            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                        ) || i.data.is_empty()
                            || !i.data.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
                            })
                    })
                {
                    return Err("Invalid image attachment".into());
                }
                if self.running || self.queued.is_some() {
                    return Err("A turn is already active".into());
                }
                if text.trim().is_empty() || text.len() > MAX_PROMPT_BYTES {
                    return Err("Invalid prompt length".into());
                }
                if self.ready {
                    self.prompt(text, images);
                } else {
                    self.queued = Some((text, images));
                }
            }
            ChatInput::Cancel => {
                if self.queued.is_some() {
                    self.finish(true);
                } else if self.running && !self.cancelling {
                    self.cancelling = true;
                    for (_, request) in self.permissions.drain() {
                        self.out.push(Output::Write(request.deny));
                    }
                    self.cancel();
                }
            }
            ChatInput::Permission { ticket, allow } => {
                if let Some(request) = self.permissions.remove(&ticket) {
                    let reply = if allow {
                        request.allow.unwrap_or(request.deny)
                    } else {
                        request.deny
                    };
                    self.write(reply);
                }
            }
            ChatInput::Model { id } => {
                if !self.ready || self.running || !self.models.iter().any(|m| m.id == id) {
                    return Err("Unavailable model".into());
                }
                let change = match self.driver {
                    Driver::Acp(_) => Some(if let Some(config) = &self.model_config {
                        rpc(
                            6,
                            "session/set_config_option",
                            json!({"sessionId":self.session,"configId":config,"value":id}),
                        )
                    } else {
                        rpc(
                            6,
                            "session/set_model",
                            json!({"sessionId":self.session,"modelId":id}),
                        )
                    }),
                    Driver::Claude => Some(claude_request(
                        "model",
                        json!({"subtype":"set_model","model":id}),
                    )),
                    Driver::Codex => None,
                    Driver::Pi => {
                        let (provider, model) = id.split_once('/').ok_or("Missing Pi provider")?;
                        Some(json!({"type":"set_model","provider":provider,"modelId":model}))
                    }
                };
                self.effort = None;
                self.model = Some(id);
                if let Some(change) = change {
                    self.write(change);
                }
                self.ready("", "");
            }
        }
        Ok(())
    }

    fn prompt(&mut self, text: String, images: Vec<cob_server_protocol::ChatImage>) {
        self.running = true;
        self.streamed = false;
        self.had_text = false;
        let mut message = match self.driver {
            Driver::Acp(_) => rpc(
                3,
                "session/prompt",
                json!({
                    "sessionId":self.session, "prompt":[{"type":"text","text":text}]
                }),
            ),
            Driver::Codex => {
                let mut params = json!({"threadId":self.session, "input":[{"type":"text","text":text,"text_elements":[]}]});
                if let Some(model) = &self.model {
                    params["model"] = json!(model);
                }
                // Explicitly restore both sandbox and reviewer after a more permissive turn.
                let (sandbox,approval,reviewer)=match self.mode.as_str(){
                    "acceptEdits"=>("workspaceWrite","on-request","user"),
                    "auto"=>("workspaceWrite","on-request","auto_review"),
                    "bypassPermissions"=>("dangerFullAccess","never","user"),
                    _=>("readOnly","on-request","user"),
                };
                params["sandboxPolicy"]=json!({"type":sandbox});
                params["approvalPolicy"]=json!(approval);
                params["approvalsReviewer"]=json!(reviewer);
                rpc(3, "turn/start", params)
            }
            Driver::Claude => json!({"type":"user","message":{"role":"user","content":text},
                "parent_tool_use_id":null, "session_id":self.session.as_deref().unwrap_or("")}),
            Driver::Pi => json!({"type":"prompt","message":text}),
        };
        match self.driver {
            Driver::Codex => {
                let params = &mut message["params"];
                if let Some(level) = &self.effort {
                    params["effort"] = json!(level);
                }
                let input = params["input"].as_array_mut().unwrap();
                if let Some(name) = text.split_whitespace().next()
                    && let Some(path) = self.skills.get(name)
                {
                    input.push(
                        json!({"type":"skill","name":name.trim_start_matches('$'),"path":path}),
                    );
                }
                for i in images {
                    input.push(
                        json!({"type":"image","url":format!("data:{};base64,{}",i.mime,i.data)}),
                    );
                }
            }
            Driver::Claude if !images.is_empty() => {
                let mut parts = vec![json!({"type":"text","text":text})];
                parts.extend(images.into_iter().map(|i|json!({"type":"image","source":{"type":"base64","media_type":i.mime,"data":i.data}})));
                message["message"]["content"] = Value::Array(parts);
            }
            Driver::Acp(_) => {
                for i in images {
                    message["params"]["prompt"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"type":"image","mimeType":i.mime,"data":i.data}));
                }
            }
            Driver::Pi if !images.is_empty() => {
                message["images"] = Value::Array(
                    images
                        .into_iter()
                        .map(|i| json!({"type":"image","mimeType":i.mime,"data":i.data}))
                        .collect(),
                )
            }
            _ => {}
        }
        self.write(message);
    }

    fn cancel(&mut self) {
        let request = match self.driver {
            Driver::Acp(_) => json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}}),
            Driver::Codex if self.turn.is_none() => return,
            Driver::Codex => rpc(4, "turn/interrupt", json!({"threadId":self.session,"turnId":self.turn})),
            Driver::Claude => claude_request("stop", json!({"subtype":"interrupt"})),
            Driver::Pi => json!({"type":"abort"}),
        };
        self.write(request);
    }

    fn ask(&mut self, title: &str, detail: &str, allow: Option<Value>, deny: Value) {
        if self.cancelling || self.permissions.len() >= 32 {
            self.write(deny);
            return;
        }
        let allow = allow.filter(|_| detail.len() <= APPROVAL_BYTES && title.len() <= 512);
        self.ticket += 1;
        self.emit(Event::Permission {
            ticket:self.ticket, title:short(title, 512), detail:short(detail, APPROVAL_BYTES),
            can_allow: allow.is_some(),
        });
        self.permissions.insert(self.ticket, Permission {allow, deny});
    }

    pub(super) fn receive(&mut self, msg: &Value) -> Result<(), String> {
        match self.driver {
            Driver::Claude => self.claude(msg),
            Driver::Pi => self.pi(msg),
            Driver::Acp(_) | Driver::Codex => {
                let method = str_at(msg, "/method");
                let id = &msg["id"];
                if !method.is_empty() && !id.is_null() {
                    self.request(method, id, &msg["params"]);
                } else if self.driver == Driver::Codex && self.account_reply(msg) {
                    // Optional usage reads have their own error path. A failed
                    // lookup must never end a turn or close the agent process.
                    return Ok(());
                } else if *id==10 {
                    let items=super::sessions::from_rpc(&msg["result"], &self.cwd, self.driver==Driver::Codex);
                    let error=(!msg["error"].is_null()).then(||short(str_at(msg,"/error/message"),512));
                    self.emit(Event::Sessions{items,error});
                } else if *id==9 && matches!(self.driver,Driver::Acp(_)) {
                    let error = (!msg["error"].is_null()).then(|| short(str_at(msg,"/error/message"),512));
                    if self.pending_mode.is_some() && error.is_none() && self.read_mode_config(&msg["result"]) {
                        self.pending_mode = None;
                        self.report_modes(None);
                    } else {
                        self.mode_response(error);
                    }
                } else if !msg["error"].is_null() {
                    if *id == 5 || *id == 8 { return Ok(()); } // optional model listing
                    return Err(short(str_at(msg, "/error/message"), 4096));
                } else if self.driver == Driver::Codex {
                    self.codex(method, msg)?;
                } else {
                    self.acp(method, msg)?;
                }
                Ok(())
            }
        }
    }

    fn request(&mut self, method: &str, id: &Value, p: &Value) {
        let reply = |result:Value| json!({"jsonrpc":"2.0","id":id,"result":result});
        match (self.driver, method) {
            (Driver::Acp(_), "session/request_permission") => {
                let opts = p["options"].as_array().map(Vec::as_slice).unwrap_or_default();
                let select = |kind: &str| opts.iter().find(|o| o["kind"] == kind)
                    .and_then(|o| o["optionId"].as_str()).map(|option| reply(json!({
                        "outcome":{"outcome":"selected","optionId":option}
                    })));
                let deny = select("reject_once").unwrap_or_else(|| reply(json!({"outcome":{"outcome":"cancelled"}})));
                let tool = &p["toolCall"];
                self.ask(str_at(tool,"/title"), &tool.to_string(), select("allow_once"), deny);
            }
            (Driver::Codex, "item/commandExecution/requestApproval" | "item/fileChange/requestApproval") => {
                let title = if method.contains("commandExecution") { "Run command" } else { "Apply file changes" };
                self.ask(title, &p.to_string(), Some(reply(json!({"decision":"accept"}))), reply(json!({"decision":"decline"})));
            }
            (Driver::Codex, "item/permissions/requestApproval") => {
                self.ask("Request permissions", &p.to_string(),
                    Some(reply(json!({"permissions":p["permissions"], "scope":"turn"}))),
                    reply(json!({"permissions":{}, "scope":"turn"})));
            }
            // Do not advertise or emulate host file/terminal access.
            _ => self.write(json!({"jsonrpc":"2.0","id":id,
                "error":{"code":-32601,"message":"Unsupported client method"}})),
        }
    }

    fn acp(&mut self, method: &str, msg: &Value) -> Result<(), String> {
        let result = &msg["result"];
        match msg["id"].as_u64() {
            Some(1) => {
                if result["protocolVersion"] != 1 { return Err("Unsupported ACP version".into()); }
                self.acp_list=result.pointer("/agentCapabilities/sessionCapabilities/list").is_some_and(Value::is_object)
                    && (result["agentCapabilities"]["loadSession"]==true || result.pointer("/agentCapabilities/sessionCapabilities/resume").is_some_and(Value::is_object));
                let mut params = json!({"cwd":self.cwd, "mcpServers":[]});
                let method = if let Some(id) = &self.session {
                    params["sessionId"] = json!(id);
                    if result["agentCapabilities"]["loadSession"] == true { "session/load" }
                    else if result.pointer("/agentCapabilities/sessionCapabilities/resume").is_some_and(|v| v.is_object()) { "session/resume" }
                    else { return Err("This agent cannot load saved conversations. Start a new chat.".into()); }
                } else { "session/new" };
                self.write(rpc(2, method, params));
            }
            Some(2) => {
                let id = str_at(result, "/sessionId");
                if !id.is_empty() && !valid_session_id(id) || id.is_empty() && self.session.is_none() {
                    return Err("Invalid ACP session id".into());
                }
                if self.read_mode_config(result) {
                    self.report_modes(None);
                } else if let Some(modes)=result["modes"]["availableModes"].as_array(){
                    self.mode=str_at(result,"/modes/currentModeId").to_owned();
                    self.modes=modes.iter().filter_map(|m|{
                        let id=m["id"].as_str()?;
                        if id.is_empty() || id.len()>128{return None;}
                        Some(ChatMode{id:id.into(),name:short(m["name"].as_str().unwrap_or(id),100)})
                    }).take(50).collect();
                    self.report_modes(None);
                }
                if let Some(option)=result["configOptions"].as_array().and_then(|items|items.iter().find(|v|v["category"]=="thought_level" || v["id"]=="reasoning_effort")) {
                    self.effort_config=option["id"].as_str().map(String::from);
                    self.levels=option["options"].as_array().into_iter().flatten().filter_map(|v|v["value"].as_str()).take(12).map(String::from).collect();
                }
                self.models(&result["models"]["availableModels"], "modelId", "name");
                if let Some(config) = result["configOptions"].as_array().and_then(|items|
                    items.iter().find(|v| v["category"]=="model" || v["id"]=="model")) {
                    self.model_config = config["id"].as_str().map(String::from);
                    self.models(&config["options"], "value", "name");
                    self.ready(id, str_at(config, "/currentValue"));
                } else {
                    self.ready(id, str_at(result, "/models/currentModelId"));
                }
            }
            Some(6 | 7) => {
                if self.read_mode_config(result) && self.pending_mode.is_none() {
                    self.report_modes(None);
                }
            }
            Some(3) => match str_at(result, "/stopReason") {
                "end_turn" => self.finish(false),
                "cancelled" => self.finish(true),
                reason => return Err(format!("Agent stopped: {reason}")),
            },
            _ if method == "session/update" => {
                let update = &msg["params"]["update"];
                if update["sessionUpdate"]=="available_commands_update" && self.session.as_deref().is_none_or(|s|msg["params"]["sessionId"]==s) {
                    self.commands(&update["availableCommands"]);
                }
                if !self.ready || msg["params"]["sessionId"].as_str() != self.session.as_deref() { return Ok(()); }
                match str_at(update,"/sessionUpdate") {
                    "config_option_update" => {
                        if self.read_mode_config(update) {
                            // An empty acknowledgement must not undo the agent's selection.
                            if let Some(pending) = &mut self.pending_mode {
                                pending.clone_from(&self.mode);
                            } else {
                                self.report_modes(None);
                            }
                        }
                    }
                    "current_mode_update" if self.mode_config.is_none() => {
                        let mode = str_at(update, "/currentModeId");
                        if self.modes.iter().any(|m| m.id == mode) {
                            self.mode = mode.to_owned();
                            if self.pending_mode.is_none() {
                                self.report_modes(None);
                            }
                        }
                    }
                    "agent_message_chunk" => self.text(str_at(update,"/content/text")),
                    "tool_call" | "tool_call_update" => self.activity(str_at(update,"/title")),
                    "plan" => if let Some(entry) = update["entries"].as_array().and_then(|entries| entries.iter().find(|e| e["status"] == "in_progress")) {
                        self.activity(str_at(entry,"/content"));
                    },
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn codex(&mut self, method: &str, msg: &Value) -> Result<(), String> {
        let result = &msg["result"];
        let p = &msg["params"];
        if let Some(thread) = p["threadId"].as_str()
            && self.session.as_deref().is_some_and(|s| s != thread) { return Ok(()); }
        // A late notification from a previous turn can share the current thread.
        // Item events carry turnId, while turn/completed embeds the turn.
        if method.starts_with("item/") || method == "turn/completed" {
            let incoming = p["turnId"].as_str().or_else(|| p["turn"]["id"].as_str());
            if !self.running || matches!((self.turn.as_deref(), incoming), (Some(active), Some(id)) if active != id) {
                return Ok(());
            }
        }
        match msg["id"].as_u64() {
            Some(1) => {
                self.write(json!({"method":"initialized","params":{}}));
                let mut params = json!({"cwd":self.cwd,"approvalPolicy":"on-request","sandbox":"read-only"});
                let method = if let Some(id) = &self.session {
                    params["threadId"] = json!(id);
                    "thread/resume"
                } else { "thread/start" };
                self.write(rpc(2, method, params));
                self.write(rpc(8,"skills/list",json!({"cwds":[self.cwd]})));
                self.write(rpc(5, "model/list", json!({"limit":100})));
            }
            Some(2) => {
                let id = str_at(result,"/thread/id");
                if !valid_session_id(id) { return Err("Invalid Codex thread id".into()); }
                if self.session.as_deref()==Some(id){
                    let turns=super::sessions::codex_transcript(&result["thread"],&self.cwd);
                    if !turns.is_empty(){self.emit(Event::Transcript{turns});}
                }
                self.ready(id, str_at(result,"/model"));
            }
            Some(8)=>{
                self.skills.clear();
                let mut details=Vec::new();
                for skill in result["data"].as_array().into_iter().flatten().flat_map(|v|v["skills"].as_array().into_iter().flatten()){
                    let name=str_at(skill,"/name");
                    let path=str_at(skill,"/path");
                    if skill["enabled"]==false || path.is_empty() || name.is_empty() || name.len()>128 || name.contains(char::is_whitespace){continue;}
                    let name=format!("${name}");
                    if self.skills.contains_key(&name){continue;}
                    self.skills.insert(name.clone(),path.to_owned());
                    details.push(CommandInfo{name,hint:String::new(),description:short(str_at(skill,"/description"),512)});
                    if details.len()>=500 {break;}
                }
                details.sort_by(|a,b|a.name.cmp(&b.name));
                let names=details.iter().map(|d|d.name.clone()).collect();
                self.emit(Event::Commands{names,details});
            }
            Some(5) if !self.ready => self.startup_models=Some(result["data"].clone()),
            Some(5) => self.models(&result["data"], "id", "displayName"),
            _ if method=="thread/tokenUsage/updated"=>{
                let usage=&p["tokenUsage"]["total"];
                if let (Some(input),Some(output))=(usage["inputTokens"].as_u64(),usage["outputTokens"].as_u64()){
                    self.emit(Event::Usage{input,output});
                }
            }
            Some(3) | None if method == "turn/started" || msg["id"] == 3 => {
                if self.running && self.turn.is_none() {
                    self.turn = result.pointer("/turn/id").or_else(||p.pointer("/turn/id")).and_then(Value::as_str).map(String::from);
                    if self.cancelling { self.cancel(); }
                }
            }
            _ if method == "item/agentMessage/delta" => {
                self.streamed = true;
                self.text(str_at(p,"/delta"));
            }
            _ if method == "item/started" || method == "item/completed" => {
                let item = &p["item"];
                match str_at(item, "/type") {
                    "agentMessage" if method == "item/completed" => {
                        if !self.streamed { self.text(str_at(item, "/text")); }
                        self.streamed = false;
                    }
                    "commandExecution" if method == "item/started" => self.activity(str_at(item, "/command")),
                    "fileChange" => self.activity(str_at(item,"/changes/0/path")),
                    "mcpToolCall" => self.activity(str_at(item, "/tool")),
                    "collabAgentToolCall" => self.activity(str_at(item,"/prompt")),
                    _ => {}
                }
            }
            _ if method == "turn/completed" => {
                if p["turn"]["status"] == "failed" && !self.cancelling {
                    return Err(short(str_at(p, "/turn/error/message"), 4096));
                }
                self.finish(p["turn"]["status"] == "interrupted");
            }
            _ => {}
        }
        Ok(())
    }

    fn claude(&mut self, msg: &Value) -> Result<(), String> {
        match str_at(msg,"/type") {
            "control_response" => {
                if msg["response"]["request_id"]=="mode"{
                    let error=(msg["response"]["subtype"]!="success").then(||short(&msg["response"]["error"].to_string(),512));
                    self.mode_response(error);
                    return Ok(());
                }
                if msg["response"]["subtype"] == "error" {
                    return Err(short(&msg["response"]["error"].to_string(), 4096));
                }
                if msg["response"]["request_id"] == "init" {
                    if let Some(id)=self.session.as_deref(){
                        let turns=super::sessions::claude_transcript(&self.cwd,id);
                        if !turns.is_empty(){self.emit(Event::Transcript{turns});}
                    }
                    self.commands(&msg["response"]["response"]["commands"]);
                    self.models(&msg["response"]["response"]["models"], "value", "displayName");
                    self.ready("", "");
                }
            }
            "control_request" => {
                let r = &msg["request"];
                let id = &msg["request_id"];
                let deny = claude_reply(id,json!({"behavior":"deny","message":"Permission declined"}));
                if r["subtype"] == "can_use_tool" {
                    let input = &r["input"];
                    self.ask(str_at(r,"/tool_name"), &input.to_string(),
                        Some(claude_reply(id,json!({"behavior":"allow","updatedInput":input}))), deny);
                } else {
                    self.write(json!({"type":"control_response","response":{"subtype":"error","request_id":id,"error":"Unsupported request"}}));
                }
            }
            "system" if msg["subtype"] == "init" => self.ready(str_at(msg,"/session_id"),str_at(msg,"/model")),
            "stream_event" if msg["event"]["delta"]["type"] == "text_delta" => {
                self.streamed = true;
                self.text(str_at(msg, "/event/delta/text"));
            }
            "assistant" => {
                if let Some(parts) = msg["message"]["content"].as_array() {
                    for part in parts {
                        match str_at(part,"/type") {
                            "text" if !self.streamed => self.text(str_at(part,"/text")),
                            "tool_use" => self.activity(str_at(part,"/name")),
                            _ => {}
                        }
                    }
                }
                self.streamed = false;
            }
            "result" => {
                if let (Some(input),Some(output))=(msg["usage"]["input_tokens"].as_u64(),msg["usage"]["output_tokens"].as_u64()){
                    self.emit(Event::Usage{input,output});
                }
                if msg["is_error"] == true && !self.cancelling {
                    return Err(short(&msg["result"].as_str().map(String::from).unwrap_or_else(||msg["errors"].to_string()), 4096));
                }
                if !self.had_text { self.text(str_at(msg,"/result")); }
                self.finish(false);
            }
            _ => {}
        }
        Ok(())
    }

    fn pi(&mut self, msg: &Value) -> Result<(), String> {
        match str_at(msg, "/type") {
            "response" if msg["command"] == "get_available_models" => {
                if let Some(models) = msg["data"]["models"].as_array() {
                    let choices=models.iter().filter_map(|m|{
                        let provider=m["provider"].as_str()?;
                        let id=m["id"].as_str()?;
                        let name=m["name"].as_str().unwrap_or(id);
                        let levels=if m["reasoning"]==true{vec!["off","minimal","low","medium","high"]}else{vec![]};
                        Some(json!({"id":format!("{provider}/{id}"),"name":format!("{name} · {provider}"),"supportedEffortLevels":levels}))
                    }).collect();
                    self.models(&Value::Array(choices), "id", "name");
                }
            }
            "response" if msg["command"] == "get_commands" => {
                self.commands(&msg["data"]["commands"])
            }
            "response" if msg["success"] == false => {
                return Err(short(str_at(msg, "/error"), 4096));
            }
            "response" if msg["command"]=="compact"=>self.finish(false),
            "response" if msg["command"] == "get_state" => {
                self.write(json!({"type":"get_commands"}));
                self.write(json!({"type":"get_available_models"}));
                let model = &msg["data"]["model"];
                let id = match (model["provider"].as_str(), model["id"].as_str()) {
                    (Some(provider), Some(id)) => format!("{provider}/{id}"),
                    _ => String::new(),
                };
                self.ready(str_at(msg, "/data/sessionId"), &id);
            }
            "message_update" if msg["assistantMessageEvent"]["type"] == "text_delta" => {
                self.streamed = true;
                self.text(str_at(msg, "/assistantMessageEvent/delta"));
            }
            "message_end" if msg["message"]["role"] == "assistant" => {
                if msg["message"]["stopReason"] == "error" {
                    return Err(short(str_at(msg, "/message/errorMessage"), 4096));
                }
                if !self.streamed
                    && let Some(parts) = msg["message"]["content"].as_array()
                {
                    for part in parts {
                        self.text(str_at(part, "/text"));
                    }
                }
                self.streamed = false;
            }
            "tool_execution_start" => self.activity(str_at(msg, "/toolName")),
            "extension_ui_request" => {
                self.write(json!({"type":"extension_ui_response","id":msg["id"],"cancelled":true}))
            }
            "agent_end" => self.finish(false),
            _ => {}
        }
        Ok(())
    }
}
