//! Agent entry points. The id, never a shell command supplied over RPC,
//! selects the executable and its stdio protocol. Prompts travel over stdin.
use crate::{AgentDefinition, DiscoveryOptions, find_executable, searchable_bins};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    Acp(&'static [&'static str]),
    Codex,
    Claude,
    Pi,
}

pub fn driver(id: &str) -> Option<Driver> {
    use Driver::*;
    Some(match id {
        "codex" => Codex,
        "claude" => Claude,
        "pi" => Pi,
        "grok" => Acp(&["agent", "stdio"]),
        "copilot" | "auggie" | "qwen" | "cline" | "codebuddy" | "qoder-cn" => Acp(&["--acp"]),
        "gemini" => Acp(&["--acp", "--approval-mode", "default"]),
        "cursor" => Acp(&["--disable-auto-update", "acp"]),
        "kiro" => Acp(&["acp", "--agent-engine", "v3", "--auth-method", "cli"]),
        "droid" => Acp(&["exec", "--output-format", "acp"]),
        "dsh" => Acp(&["--profile", "acp"]),
        "devin" => Acp(&["acp", "--process-model", "in-process"]),
        "opencode" | "opencode2" | "omp" | "antigravity" | "kimi" | "hermes" | "goose"
        | "kilo" | "mimo" | "minimax" | "muse" => Acp(&["acp"]),
        _ => return None,
    })
}

impl Driver {
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::Acp(args) => args,
            Self::Codex => &["app-server"],
            Self::Claude => &[
                "--print", "--input-format", "stream-json", "--output-format", "stream-json",
                "--verbose", "--include-partial-messages", "--permission-prompt-tool", "stdio",
            ],
            Self::Pi => &["--mode", "rpc"],
        }
    }
}

/// Avoid looking for executables in an untrusted checkout. For DeepSeek the
/// standalone TUI and the ACP program are separate distributions.
pub fn executable(agent: &AgentDefinition, chat: bool) -> Option<PathBuf> {
    let options = DiscoveryOptions::default();
    if agent.id == "dsh" {
        return find_executable(if chat { "dsh" } else { "dsh-tui" }, &options);
    }
    searchable_bins(agent)
        .into_iter()
        .filter_map(|bin| find_executable(bin, &options))
        .find(|path| path.is_absolute())
}

/// Resolve the chat picker on the current host without starting any CLI.
/// Keep registry order, including launchers that only support a terminal.
pub fn discover_launchers() -> Vec<crate::AgentView> {
    crate::resolve_registry(&[], &[])
        .into_iter()
        .map(|agent| {
            let definition = &agent.definition;
            let path = executable(definition, driver(&definition.id).is_some());
            let installed = path.is_some();
            crate::AgentView {
                agent,
                installed,
                path,
                version: None,
                health: if installed {
                    crate::AgentHealth::Ok
                } else {
                    crate::AgentHealth::Missing
                },
            }
        })
        .collect()
}

/// Short fallback when the provider has not named the conversation yet.
pub fn prompt_title(prompt: &str) -> String {
    let line = prompt.lines().map(str::trim).find(|s| !s.is_empty()).unwrap_or_default();
    let mut chars = line.chars();
    let mut title: String = chars.by_ref().take(40).collect();
    if chars.next().is_some() {
        title.push('…');
    }
    title
}

/// Only opaque ids are allowed in command arguments. In particular a server
/// or provider cannot supply options, file paths or a shell expression.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 160 && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'_' | b'-'))
}

/// The original chat remains usable. Where the provider supports it, fork
/// into a new conversation so that two writers never share a session file.
pub fn terminal_command(agent: &AgentDefinition, fork: Option<&str>) -> Option<String> {
    let command = match (agent.id.as_str(), fork) {
        (_, Some(id)) if !valid_session_id(id) => return None,
        ("claude", Some(id)) => format!("claude --resume {id} --fork-session"),
        ("codex", Some(id)) => format!("codex fork {id}"),
        (_, Some(_)) => return None,
        ("rovo", _) => "acli rovodev run".into(),
        ("kiro", _) => "kiro-cli chat --tui".into(),
        ("hermes", _) => "hermes --tui".into(),
        ("dsh", _) => "dsh-tui .".into(),
        ("opencode2", _) => "opencode2 --standalone".into(),
        ("openclaw", _) => "openclaw tui".into(),
        _ => agent.bin.clone(),
    };
    command.split(' ').all(|arg| arg.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))).then_some(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin_catalog;

    #[test]
    fn chat_implementations_resolve_to_cli_entries() {
        let catalog = builtin_catalog();
        for id in ["claude", "codex", "grok", "opencode", "opencode2", "pi", "omp",
            "antigravity", "copilot", "kimi", "cursor", "hermes", "kiro", "goose", "auggie",
            "gemini", "droid", "kilo", "mimo", "qwen", "muse", "dsh", "codebuddy",
            "qoder-cn", "minimax", "devin", "cline"] {
            assert!(driver(id).is_some(), "{id}");
            assert!(catalog.iter().any(|a| a.id == id), "{id}");
        }
        assert!(driver("aider").is_none());
        for agent in catalog {
            assert!(terminal_command(&agent, None).is_some(), "{}", agent.id);
            assert!(terminal_command(&agent, Some("id & echo")).is_none());
            assert!(terminal_command(&agent, Some("--last")).is_none());
        }
    }
}
