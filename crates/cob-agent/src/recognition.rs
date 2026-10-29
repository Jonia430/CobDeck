//! Tiny line editor and command recognition for agent auto-detection.
//!
//! Recognition runs on Enter only, on a bounded buffer of typed input. Parsing
//! is deliberately conservative: it strips env assignments and common wrappers,
//! then matches the executable against the registry.

use std::path::Path;

use crate::definition::{AgentRef, RegistryAgent, tokenize_args};

const MAX_LINE: usize = 2048;

#[derive(Default)]
pub struct LineEditor {
    buffer: String,
    state: EscapeState,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum EscapeState {
    #[default]
    Normal,
    Esc,
    Csi,
    Osc,
}

impl LineEditor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw keyboard bytes. Returns lines completed by Enter.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in bytes {
            match self.state {
                EscapeState::Esc => match byte {
                    b'[' => self.state = EscapeState::Csi,
                    b']' => self.state = EscapeState::Osc,
                    _ => self.state = EscapeState::Normal,
                },
                EscapeState::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.state = EscapeState::Normal;
                    }
                }
                EscapeState::Osc => {
                    if byte == 0x07 {
                        self.state = EscapeState::Normal;
                    } else if byte == 0x1b {
                        self.state = EscapeState::Esc;
                    }
                }
                EscapeState::Normal => match byte {
                    0x1b => self.state = EscapeState::Esc,
                    b'\r' | b'\n' => {
                        let line = std::mem::take(&mut self.buffer);
                        if !line.trim().is_empty() {
                            lines.push(line);
                        }
                    }
                    0x7f | 0x08 => {
                        self.buffer.pop();
                    }
                    0x03 | 0x15 => {
                        self.buffer.clear();
                    }
                    byte if byte.is_ascii_graphic() || byte == b' ' => {
                        if self.buffer.len() < MAX_LINE {
                            self.buffer.push(byte as char);
                        }
                    }
                    _ => {}
                },
            }
        }
        lines
    }

    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.state = EscapeState::Normal;
    }
}

/// Returns true for commands that should clear the recognized agent.
pub fn is_agent_exit(line: &str) -> bool {
    let tokens = tokenize_args(line);
    matches!(
        tokens.first().map(String::as_str),
        Some("exit" | "logout" | "quit")
    )
}

/// Match the command at the end of a shell line (including `cd x && agent`).
pub fn recognize_command(line: &str, registry: &[RegistryAgent]) -> Option<AgentRef> {
    for segment in line.split([';', '\n']).flat_map(|part| part.split("&&")) {
        for segment in segment.split("||") {
            if let Some(agent) = recognize_segment(segment, registry) {
                return Some(agent);
            }
        }
    }
    None
}

fn recognize_segment(segment: &str, registry: &[RegistryAgent]) -> Option<AgentRef> {
    let tokens = tokenize_args(segment);
    let candidate = executable_token(&tokens)?;
    match_executable(registry, &candidate)
}

/// Match a bare executable name or path against the registry. Shared with
/// process-tree detection, which sees the same names but from the OS.
pub(crate) fn match_executable(registry: &[RegistryAgent], token: &str) -> Option<AgentRef> {
    let raw = token.to_ascii_lowercase();
    let base = basename(&raw);
    registry
        .iter()
        .filter(|agent| agent.enabled)
        .find(|agent| matches_agent(agent, &raw, &base))
        .map(RegistryAgent::agent_ref)
}

fn matches_agent(agent: &RegistryAgent, raw: &str, base: &str) -> bool {
    let definition = &agent.definition;
    let command = basename(&definition.bin.to_ascii_lowercase());
    let aliases = definition
        .aliases
        .iter()
        .map(|alias| alias.to_ascii_lowercase());
    if command == base || command == raw {
        return true;
    }
    aliases.into_iter().any(|alias| {
        alias == raw || alias == base || alias.rsplit('/').next().is_some_and(|tail| tail == base)
    })
}

fn executable_token(tokens: &[String]) -> Option<String> {
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index].as_str();
        if is_env_assignment(token) {
            index += 1;
            continue;
        }
        match token {
            "sudo" | "doas" => {
                index += 1;
                while index < tokens.len() && tokens[index].starts_with('-') {
                    let flag = tokens[index].as_str();
                    index += 1;
                    if matches!(flag, "-u" | "-g" | "-p" | "-C" | "-h" | "-r" | "-t")
                        && index < tokens.len()
                    {
                        index += 1;
                    }
                }
                continue;
            }
            "command" | "exec" | "builtin" => {
                index += 1;
                while index < tokens.len() && is_env_assignment(&tokens[index]) {
                    index += 1;
                }
                continue;
            }
            "env" => {
                index += 1;
                continue;
            }
            "npx" | "bunx" | "pnpx" => {
                index += 1;
                while index < tokens.len() && tokens[index].starts_with('-') {
                    index += 1;
                }
                return tokens.get(index).cloned();
            }
            "pnpm" | "yarn" => {
                if tokens
                    .get(index + 1)
                    .is_some_and(|next| matches!(next.as_str(), "dlx" | "exec" | "x"))
                {
                    index += 2;
                    while index < tokens.len() && tokens[index].starts_with('-') {
                        index += 1;
                    }
                    return tokens.get(index).cloned();
                }
                return tokens.get(index).cloned();
            }
            _ => return Some(token.to_string()),
        }
    }
    None
}

fn is_env_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key
            .chars()
            .next()
            .is_some_and(|ch| ch == '_' || ch.is_ascii_alphabetic())
        && key
            .chars()
            .all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn basename(value: &str) -> String {
    let name = Path::new(value)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(value);
    let lower = name.to_ascii_lowercase();
    for extension in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stripped) = lower.strip_suffix(extension) {
            return stripped.to_string();
        }
    }
    lower
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::{AgentDefinition, resolve_registry};

    fn registry() -> Vec<RegistryAgent> {
        let custom = AgentDefinition::new("scope-agent", "Scope Agent", "scope-agent")
            .with_aliases(&["@scope/agent", "agent"]);
        resolve_registry(&[custom], &[])
    }

    #[test]
    fn editor_handles_backspace_and_arrows() {
        let mut editor = LineEditor::new();
        let lines = editor.feed(b"clau\x1b[Dde\r");
        assert_eq!(lines, vec!["claude"]);
        assert_eq!(editor.buffer(), "");
    }

    #[test]
    fn editor_ignores_control_chords() {
        let mut editor = LineEditor::new();
        let lines = editor.feed(b"abc\x03\r");
        assert!(lines.is_empty());
        assert_eq!(editor.buffer(), "");
    }

    #[test]
    fn recognizes_direct_and_wrapped_commands() {
        let registry = registry();
        assert_eq!(
            recognize_command("claude", &registry)
                .map(|agent| agent.id)
                .as_deref(),
            Some("claude")
        );
        assert_eq!(
            recognize_command("cd repo && npx -y @scope/agent --flag", &registry)
                .map(|agent| agent.id)
                .as_deref(),
            Some("scope-agent")
        );
        assert_eq!(
            recognize_command("sudo -E claude", &registry)
                .map(|agent| agent.id)
                .as_deref(),
            Some("claude")
        );
        assert_eq!(
            recognize_command("FOO=1 codex", &registry)
                .map(|agent| agent.id)
                .as_deref(),
            Some("codex")
        );
    }

    #[test]
    fn ignores_non_commands() {
        let registry = registry();
        assert!(recognize_command("echo claude", &registry).is_none());
        assert!(recognize_command("git status", &registry).is_none());
        assert!(is_agent_exit("exit"));
        assert!(is_agent_exit("logout now"));
    }
}
