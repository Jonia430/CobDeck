//! Structured coding-agent conversations. Images use bounded base64 payloads. No shell fragments,
//! arbitrary JSON-RPC requests or credentials cross this boundary.
use serde::{Deserialize, Serialize};

/// Capability advertised by servers that answer `agent.chat` and accept
/// chat panes in workspace layouts.
pub const CAPABILITY_CHAT: &str = "chat";
pub const METHOD_CHAT: &str = "agent.chat";
pub const MAX_PROMPT_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatRequest {
    pub workspace_id: String,
    /// A unique transport handle. Separate from the provider's conversation id.
    pub handle: String,
    pub action: ChatAction,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "action")]
pub enum ChatAction {
    Open { agent: String, resume: Option<String> },
    Send { input: ChatInput },
    Read,
    Close,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ChatInput {
    Prompt { text: String },
    WithImages { text: String, images: Vec<ChatImage> },
    ListSessions,
    Compact,
    SetMode { id: String },
    Effort { level: String },
    Cancel,
    /// Valid only for this exact outstanding request. Never approve for the
    /// rest of the session, even if the agent offers that as its first option.
    Permission { ticket: u64, allow: bool },
    Model { id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatImage {
    pub mime: String,
    pub data: String,
}

pub const MAX_CHAT_IMAGE_DATA: usize = 10 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    pub hint: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSessionSummary {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMode {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatModel {
    #[serde(default)]
    pub efforts: Vec<String>,
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ChatEvent {
    Ready { session: Option<String>, model: Option<String> },
    Models { choices: Vec<ChatModel> },
    Transcript { turns: Vec<(String,String)> },
    Sessions { items: Vec<ChatSessionSummary>, error: Option<String> },
    Usage { input: u64, output: u64 },
    Commands { names: Vec<String>, #[serde(default)] details: Vec<CommandInfo> },
    Modes { choices: Vec<ChatMode>, current: String, error: Option<String> },
    Text { text: String },
    Activity { title: String },
    Permission { ticket: u64, title: String, detail: String, can_allow: bool },
    Finished { cancelled: bool },
    Error { message: String },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChatReply {
    pub events: Vec<ChatEvent>,
    pub closed: bool,
}
