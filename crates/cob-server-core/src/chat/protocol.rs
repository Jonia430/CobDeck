//! Stdio protocol state for a single conversation. Exactly one prompt can be
//! in flight. Requests from an agent have a separate id space from our own.
use std::collections::HashMap;

use cob_agent::chat::{Driver, valid_session_id};
use cob_server_protocol::{ChatEvent as Event, ChatInput, ChatModel, MAX_PROMPT_BYTES};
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
    ready: bool,
    running: bool,
    cancelling: bool,
    queued: Option<String>,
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

fn short(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        text.to_owned()
    } else {
        format!("{}…", &text[..text.floor_char_boundary(limit)])
    }
}

fn rpc(id: u64, method: &str, params: Value) -> Value {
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
            driver, cwd, session, turn: None, ready: false, running: false,
            cancelling: false, queued: None, streamed: false, had_text: false,
            model: None, models: Vec::new(), model_config: None, ticket: 0,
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
        self.ready = true;
        self.emit(Event::Ready { session: self.session.clone(), model: self.model.clone() });
        if let Some(prompt) = self.queued.take() {
            self.prompt(prompt);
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

    fn models(&mut self, list: &Value, key: &str, label: &str) {
        let Some(list) = list.as_array() else { return };
        let choices: Vec<_> = list.iter().filter_map(|item| {
            let id = item[key].as_str()?;
            if id.is_empty() || id.len() > 256 { return None; }
            Some(ChatModel { id: id.into(), name: short(item[label].as_str().unwrap_or(id), 150) })
        }).take(300).collect();
        if !choices.is_empty() {
            self.models = choices.clone();
            self.emit(Event::Models { choices });
        }
    }

    pub(super) fn input(&mut self, input: ChatInput) -> Result<(), String> {
        match input {
            ChatInput::Prompt { text } => {
                if self.running || self.queued.is_some() { return Err("A turn is already active".into()); }
                if text.trim().is_empty() || text.len() > MAX_PROMPT_BYTES { return Err("Invalid prompt length".into()); }
                if self.ready { self.prompt(text); } else { self.queued = Some(text); }
            }
            ChatInput::Cancel => {
                if self.queued.is_some() { self.finish(true); }
                else if self.running && !self.cancelling {
                    self.cancelling = true;
                    for (_, request) in self.permissions.drain() {
                        self.out.push(Output::Write(request.deny));
                    }
                    self.cancel();
                }
            }
            ChatInput::Permission { ticket, allow } => {
                if let Some(request) = self.permissions.remove(&ticket) {
                    let reply = if allow { request.allow.unwrap_or(request.deny) } else { request.deny };
                    self.write(reply);
                }
            }
            ChatInput::Model { id } => {
                if self.running || !self.models.iter().any(|m| m.id == id) {
                    return Err("Unavailable model".into());
                }
                let change = match self.driver {
                    Driver::Acp(_) => Some(if let Some(config) = &self.model_config {
                        rpc(6, "session/set_config_option", json!({"sessionId":self.session,"configId":config,"value":id}))
                    } else {
                        rpc(6, "session/set_model", json!({"sessionId":self.session,"modelId":id}))
                    }),
                    Driver::Claude => Some(claude_request("model", json!({"subtype":"set_model","model":id}))),
                    Driver::Codex | Driver::Pi => None,
                };
                self.model = Some(id);
                if let Some(change) = change { self.write(change); }
                self.ready("", "");
            }
        }
        Ok(())
    }

    fn prompt(&mut self, text: String) {
        self.running = true;
        self.streamed = false;
        self.had_text = false;
        let message = match self.driver {
            Driver::Acp(_) => rpc(3, "session/prompt", json!({
                "sessionId":self.session, "prompt":[{"type":"text","text":text}]
            })),
            Driver::Codex => {
                let mut params = json!({"threadId":self.session, "input":[{"type":"text","text":text,"text_elements":[]}]});
                if let Some(model) = &self.model { params["model"] = json!(model); }
                rpc(3, "turn/start", params)
            }
            Driver::Claude => json!({"type":"user","message":{"role":"user","content":text},
                "parent_tool_use_id":null, "session_id":self.session.as_deref().unwrap_or("")}),
            Driver::Pi => json!({"type":"prompt","message":text}),
        };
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
        self.ticket += 1;
        self.emit(Event::Permission {
            ticket:self.ticket, title:short(title, 512), detail:short(detail, 32 * 1024),
            can_allow: allow.is_some() && detail.len() <= 32 * 1024 && title.len() <= 512,
        });
        let allow = allow.filter(|_| detail.len() <= 32 * 1024 && title.len() <= 512);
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
                } else if !msg["error"].is_null() {
                    if *id == 5 { return Ok(()); } // optional model listing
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
            Some(3) => match str_at(result, "/stopReason") {
                "end_turn" => self.finish(false),
                "cancelled" => self.finish(true),
                reason => return Err(format!("Agent stopped: {reason}")),
            },
            _ if method == "session/update" => {
                let update = &msg["params"]["update"];
                if !self.ready || msg["params"]["sessionId"].as_str() != self.session.as_deref() { return Ok(()); }
                match str_at(update,"/sessionUpdate") {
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
        match msg["id"].as_u64() {
            Some(1) => {
                self.write(json!({"method":"initialized","params":{}}));
                let mut params = json!({"cwd":self.cwd,"approvalPolicy":"on-request","sandbox":"read-only"});
                let method = if let Some(id) = &self.session {
                    params["threadId"] = json!(id);
                    "thread/resume"
                } else { "thread/start" };
                self.write(rpc(2, method, params));
                self.write(rpc(5, "model/list", json!({"limit":100})));
            }
            Some(2) => {
                let id = str_at(result,"/thread/id");
                if !valid_session_id(id) { return Err("Invalid Codex thread id".into()); }
                self.ready(id, str_at(result,"/model"));
            }
            Some(5) => self.models(&result["data"], "id", "displayName"),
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
                if msg["response"]["subtype"] == "error" {
                    return Err(short(&msg["response"]["error"].to_string(), 4096));
                }
                if msg["response"]["request_id"] == "init" {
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
        match str_at(msg,"/type") {
            "response" if msg["success"] == false => return Err(short(str_at(msg,"/error"),4096)),
            "response" if msg["command"] == "get_state" => self.ready(str_at(msg,"/data/sessionId"),str_at(msg,"/data/model/id")),
            "message_update" if msg["assistantMessageEvent"]["type"] == "text_delta" => {
                self.streamed = true;
                self.text(str_at(msg,"/assistantMessageEvent/delta"));
            }
            "message_end" if msg["message"]["role"] == "assistant" => {
                if msg["message"]["stopReason"] == "error" {
                    return Err(short(str_at(msg,"/message/errorMessage"),4096));
                }
                if !self.streamed && let Some(parts) = msg["message"]["content"].as_array() {
                    for part in parts { self.text(str_at(part,"/text")); }
                }
                self.streamed = false;
            }
            "tool_execution_start" => self.activity(str_at(msg,"/toolName")),
            "extension_ui_request" => self.write(json!({"type":"extension_ui_response","id":msg["id"],"cancelled":true})),
            "agent_end" => self.finish(false),
            _ => {}
        }
        Ok(())
    }
}
