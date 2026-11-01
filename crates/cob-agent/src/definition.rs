//! Agent definitions, validation, catalog merge and launch-command building.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub const AGENT_LIMITS: AgentLimits = AgentLimits {
    id: 40,
    name: 80,
    bin: 200,
    alias: 80,
    aliases: 20,
    args: 40,
    arg: 500,
    launch: 500,
    env_entries: 30,
    env_key: 64,
    env_value: 2000,
    description: 200,
    icon: 16,
};

pub struct AgentLimits {
    pub id: usize,
    pub name: usize,
    pub bin: usize,
    pub alias: usize,
    pub aliases: usize,
    pub args: usize,
    pub arg: usize,
    pub launch: usize,
    pub env_entries: usize,
    pub env_key: usize,
    pub env_value: usize,
    pub description: usize,
    pub icon: usize,
}

pub const DEFAULT_AGENT_COLOR: &str = "#8b9bb4";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    Posix,
    PowerShell,
    Cmd,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDefinition {
    pub id: String,
    pub name: String,
    pub bin: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl AgentDefinition {
    pub fn new(id: impl Into<String>, name: impl Into<String>, bin: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            bin: bin.into(),
            aliases: Vec::new(),
            args: Vec::new(),
            launch: None,
            env: BTreeMap::new(),
            description: None,
            color: None,
            icon: None,
            enabled: true,
        }
    }

    pub fn with_aliases(mut self, aliases: &[&str]) -> Self {
        self.aliases = aliases.iter().map(|alias| (*alias).to_string()).collect();
        self
    }

    pub fn with_color(mut self, color: &str) -> Self {
        self.color = Some(color.to_string());
        self
    }

    pub fn with_description(mut self, description: &str) -> Self {
        self.description = Some(description.to_string());
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentField {
    Agent,
    Id,
    Name,
    Bin,
    Aliases,
    Args,
    Launch,
    Env,
    Description,
}

impl AgentField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Id => "id",
            Self::Name => "name",
            Self::Bin => "bin",
            Self::Aliases => "aliases",
            Self::Args => "args",
            Self::Launch => "launch",
            Self::Env => "env",
            Self::Description => "description",
        }
    }
}

impl std::fmt::Display for AgentField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

static ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,39}$").expect("valid id regex"));
static ENV_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$").expect("valid env key regex"));
static COLOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#[0-9a-fA-F]{3,8}$").expect("valid color regex"));
static SAFE_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_@%+=:,./\\-]+$").expect("valid safe token regex"));

fn has_control(value: &str) -> bool {
    value.chars().any(|ch| ch.is_control() || ch == '\u{7f}')
}

fn clean_string(value: &str, max: usize) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max || has_control(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Validate and normalize an agent definition. The returned error field is a
/// stable identifier so the native settings UI can focus the right input.
pub fn validate_definition(input: AgentDefinition) -> Result<AgentDefinition, AgentField> {
    let id = input.id.trim().to_ascii_lowercase();
    if !ID_RE.is_match(&id) {
        return Err(AgentField::Id);
    }
    let name = clean_string(&input.name, AGENT_LIMITS.name).ok_or(AgentField::Name)?;
    let bin = clean_string(&input.bin, AGENT_LIMITS.bin).ok_or(AgentField::Bin)?;

    let mut aliases = Vec::new();
    if input.aliases.len() > AGENT_LIMITS.aliases {
        return Err(AgentField::Aliases);
    }
    for alias in &input.aliases {
        let trimmed = alias.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > AGENT_LIMITS.alias || has_control(trimmed) {
            return Err(AgentField::Aliases);
        }
        if !aliases.iter().any(|existing| existing == trimmed) {
            aliases.push(trimmed.to_string());
        }
    }
    if aliases.is_empty() {
        aliases.push(bin.clone());
    }

    if input.args.len() > AGENT_LIMITS.args {
        return Err(AgentField::Args);
    }
    let mut args = Vec::new();
    for arg in &input.args {
        if arg.is_empty() {
            continue;
        }
        if arg.chars().count() > AGENT_LIMITS.arg || has_control(arg) {
            return Err(AgentField::Args);
        }
        args.push(arg.clone());
    }

    let launch = match input.launch.as_deref() {
        Some(value) if !value.trim().is_empty() => {
            let value = clean_string(value, AGENT_LIMITS.launch).ok_or(AgentField::Launch)?;
            if tokenize_args(&value).is_empty() {
                return Err(AgentField::Launch);
            }
            Some(value)
        }
        _ => None,
    };

    if input.env.len() > AGENT_LIMITS.env_entries {
        return Err(AgentField::Env);
    }
    let mut env = BTreeMap::new();
    for (key, value) in &input.env {
        if !ENV_KEY_RE.is_match(key)
            || key.chars().count() > AGENT_LIMITS.env_key
            || key.to_ascii_uppercase().starts_with(cob_brand::ENV_PREFIX)
        {
            return Err(AgentField::Env);
        }
        if value.chars().count() > AGENT_LIMITS.env_value || value.contains('\0') {
            return Err(AgentField::Env);
        }
        env.insert(key.clone(), value.clone());
    }

    let description = match input.description.as_deref() {
        Some(value) if !value.trim().is_empty() => {
            if value.chars().count() > AGENT_LIMITS.description {
                return Err(AgentField::Description);
            }
            Some(value.trim().to_string())
        }
        _ => None,
    };

    let color = input
        .color
        .as_deref()
        .map(str::trim)
        .filter(|value| COLOR_RE.is_match(value))
        .unwrap_or(DEFAULT_AGENT_COLOR)
        .to_string();
    let icon = input
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.chars().count() <= AGENT_LIMITS.icon)
        .map(str::to_string);

    Ok(AgentDefinition {
        id,
        name,
        bin,
        aliases,
        args,
        launch,
        env,
        description,
        color: Some(color),
        icon,
        enabled: input.enabled,
    })
}

/// Normalize a list, dropping invalid entries and duplicate ids (last wins).
pub fn normalize_list(input: Vec<AgentDefinition>) -> Vec<AgentDefinition> {
    let mut order = Vec::new();
    let mut by_id: BTreeMap<String, AgentDefinition> = BTreeMap::new();
    for item in input {
        let Ok(value) = validate_definition(item) else {
            continue;
        };
        if !by_id.contains_key(&value.id) {
            order.push(value.id.clone());
        }
        by_id.insert(value.id.clone(), value);
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

/// Split a launch/args string into argv. Quotes group whitespace; backslash
/// escapes inside double quotes and outside quotes. No expansion/globbing.
pub fn tokenize_args(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else if ch == '\\' && active == '"' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else {
                current.push(ch);
            }
            started = true;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            started = true;
            continue;
        }
        if ch == '\\' {
            if let Some(next) = chars.next() {
                current.push(next);
            }
            started = true;
            continue;
        }
        if ch.is_whitespace() {
            if started || !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            started = false;
            continue;
        }
        current.push(ch);
        started = true;
    }
    if started || !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

pub fn quote_shell_token(token: &str, kind: ShellKind) -> String {
    let safe = SAFE_TOKEN_RE.is_match(token);
    match kind {
        ShellKind::Posix => {
            if safe {
                token.to_string()
            } else {
                format!("'{}'", token.replace('\'', "'\\''"))
            }
        }
        ShellKind::PowerShell => {
            if safe {
                token.to_string()
            } else {
                format!("'{}'", token.replace('\'', "''"))
            }
        }
        ShellKind::Cmd => {
            let cmd_safe = safe && !token.chars().any(|ch| "%!^&|<>".contains(ch));
            if cmd_safe {
                token.to_string()
            } else {
                format!("\"{}\"", token.replace('"', "\"\""))
            }
        }
    }
}

pub fn resolve_argv(definition: &AgentDefinition) -> Vec<String> {
    let mut argv = definition
        .launch
        .as_deref()
        .map(tokenize_args)
        .filter(|tokens| !tokens.is_empty())
        .unwrap_or_else(|| vec![definition.bin.clone()]);
    argv.extend(definition.args.iter().cloned());
    argv
}

pub fn build_launch_command(definition: &AgentDefinition, kind: ShellKind) -> String {
    resolve_argv(definition)
        .iter()
        .map(|token| quote_shell_token(token, kind))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentSource {
    Builtin,
    User,
    /// The agent was attributed from the pane's live process tree rather than
    /// from a typed command.
    Process,
}

#[derive(Clone, Debug)]
pub struct RegistryAgent {
    pub definition: AgentDefinition,
    pub builtin: bool,
    pub demo: bool,
    pub overridden: bool,
    pub source: AgentSource,
    pub enabled: bool,
}

impl RegistryAgent {
    pub fn agent_ref(&self) -> AgentRef {
        AgentRef {
            id: self.definition.id.clone(),
            name: self.definition.name.clone(),
            command: self.definition.bin.clone(),
            color: self
                .definition
                .color
                .clone()
                .unwrap_or_else(|| DEFAULT_AGENT_COLOR.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRef {
    pub id: String,
    pub name: String,
    pub command: String,
    pub color: String,
}

impl AgentRef {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        command: impl Into<String>,
        color: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            command: command.into(),
            color: color.into(),
        }
    }
}

fn catalog_entry(
    id: &str,
    name: &str,
    command: &str,
    aliases: &[&str],
    description: &str,
    color: &str,
) -> AgentDefinition {
    AgentDefinition::new(id, name, command)
        .with_aliases(aliases)
        .with_description(description)
        .with_color(color)
}

/// Built-in catalog. Users can disable entries or override display/args/env.
pub fn builtin_catalog() -> Vec<AgentDefinition> {
    let demo_name = format!("{} Demo", cob_brand::NAME);
    vec![
        catalog_entry(
            "claude",
            "Claude Code",
            "claude",
            &["claude", "claude-code", "@anthropic-ai/claude-code"],
            "Anthropic 的终端编程 Agent",
            "#d97757",
        ),
        catalog_entry(
            "codex",
            "Codex",
            "codex",
            &["codex", "@openai/codex"],
            "OpenAI Codex CLI",
            "#9ae6b4",
        ),
        catalog_entry(
            "aider",
            "Aider",
            "aider",
            &["aider", "aider-chat"],
            "Aider 结对编程 Agent",
            "#8bd49c",
        ),
        catalog_entry(
            "gemini",
            "Gemini CLI",
            "gemini",
            &["gemini", "@google/gemini-cli"],
            "Google Gemini 命令行 Agent",
            "#7cc4ff",
        ),
        catalog_entry(
            "opencode",
            "OpenCode",
            "opencode",
            &["opencode"],
            "开源终端 Agent",
            "#c0a4ff",
        ),
        catalog_entry(
            "crush",
            "Crush",
            "crush",
            &["crush"],
            "Charm 的终端 Agent",
            "#f0b866",
        ),
        catalog_entry(
            "cursor-agent",
            "Cursor Agent",
            "cursor-agent",
            &["cursor-agent"],
            "Cursor CLI Agent",
            "#7de0ff",
        ),
        catalog_entry("amp", "Amp", "amp", &["amp"], "Sourcegraph Amp", "#ff9b9b"),
        catalog_entry(
            "goose",
            "Goose",
            "goose",
            &["goose"],
            "Block 的本地 Agent",
            "#a9e6b8",
        ),
        catalog_entry(
            "qwen",
            "Qwen Code",
            "qwen",
            &["qwen", "qwen-code"],
            "Qwen 命令行 Agent",
            "#7aa2f7",
        ),
        catalog_entry(
            "copilot",
            "GitHub Copilot CLI",
            "copilot",
            &["copilot", "github-copilot-cli", "@github/copilot"],
            "GitHub 官方命令行 Agent",
            "#a5b4fc",
        ),
        catalog_entry(
            "openhands",
            "OpenHands",
            "openhands",
            &["openhands"],
            "开源自主编程 Agent",
            "#fca5a5",
        ),
        catalog_entry(
            cob_brand::DEMO_AGENT,
            &demo_name,
            cob_brand::DEMO_AGENT,
            &[cob_brand::DEMO_AGENT, "demo-agent"],
            "仓库内置的脚本化演示 Agent，不调用模型",
            "#c8f56a",
        ),
    ]
}

/// Merge the built-in catalog with user definitions. A user definition with a
/// built-in id overrides display fields and unions aliases; the built-in
/// command stays. Custom definitions only match their declared aliases.
pub fn resolve_registry(
    user_definitions: &[AgentDefinition],
    disabled: &[String],
) -> Vec<RegistryAgent> {
    let disabled: HashSet<&str> = disabled.iter().map(String::as_str).collect();
    let mut registry: Vec<RegistryAgent> = builtin_catalog()
        .into_iter()
        .map(|definition| {
            let id = definition.id.clone();
            let enabled = definition.enabled && !disabled.contains(id.as_str());
            RegistryAgent {
                demo: id == cob_brand::DEMO_AGENT,
                definition,
                builtin: true,
                overridden: false,
                source: AgentSource::Builtin,
                enabled,
            }
        })
        .collect();

    for user in user_definitions {
        if let Some(existing) = registry
            .iter_mut()
            .find(|agent| agent.definition.id == user.id)
        {
            let builtin_command = existing.definition.bin.clone();
            let mut aliases = existing.definition.aliases.clone();
            for alias in &user.aliases {
                if !aliases.contains(alias) {
                    aliases.push(alias.clone());
                }
            }
            existing.definition.name = user.name.clone();
            existing.definition.bin = builtin_command;
            existing.definition.aliases = aliases;
            existing.definition.args = user.args.clone();
            existing.definition.launch = user.launch.clone();
            existing.definition.env = user.env.clone();
            if user.description.is_some() {
                existing.definition.description = user.description.clone();
            }
            if user.color.is_some() {
                existing.definition.color = user.color.clone();
            }
            if user.icon.is_some() {
                existing.definition.icon = user.icon.clone();
            }
            existing.definition.enabled = user.enabled;
            existing.overridden = true;
            existing.enabled = user.enabled && !disabled.contains(user.id.as_str());
            continue;
        }

        let mut definition = user.clone();
        if definition.aliases.is_empty() {
            definition.aliases.push(definition.bin.clone());
        }
        let id = definition.id.clone();
        let enabled = definition.enabled && !disabled.contains(id.as_str());
        registry.push(RegistryAgent {
            definition,
            builtin: false,
            demo: false,
            overridden: false,
            source: AgentSource::User,
            enabled,
        });
    }

    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_handles_quotes_and_escapes() {
        assert_eq!(
            tokenize_args(r#"claude --model "claude 3" 'a b' c\ d"#),
            vec!["claude", "--model", "claude 3", "a b", "c d"]
        );
        assert_eq!(tokenize_args(r#""a\"b" c"#), vec!["a\"b", "c"]);
        assert!(tokenize_args("   ").is_empty());
    }

    #[test]
    fn quoting_per_shell() {
        assert_eq!(quote_shell_token("plain", ShellKind::Posix), "plain");
        assert_eq!(quote_shell_token("a b", ShellKind::Posix), "'a b'");
        assert_eq!(quote_shell_token("it's", ShellKind::Posix), "'it'\\''s'");
        assert_eq!(quote_shell_token("it's", ShellKind::PowerShell), "'it''s'");
        assert_eq!(quote_shell_token("a b", ShellKind::Cmd), "\"a b\"");
    }

    #[test]
    fn validation_rejects_reserved_env_and_control_chars() {
        let mut definition = AgentDefinition::new("test", "Test", "test");
        definition.env.insert("COBDECK_TOKEN".into(), "x".into());
        assert_eq!(
            validate_definition(definition).unwrap_err(),
            AgentField::Env
        );

        let mut definition = AgentDefinition::new("test", "Test\nInjected", "test");
        definition.env.clear();
        assert_eq!(
            validate_definition(definition).unwrap_err(),
            AgentField::Name
        );
    }

    #[test]
    fn registry_override_unions_aliases_and_keeps_builtin_command() {
        let mut override_def = AgentDefinition::new("claude", "My Claude", "other");
        override_def.aliases = vec!["cc".into()];
        override_def.args = vec!["--verbose".into()];
        let registry = resolve_registry(&[override_def], &[]);
        let claude = registry
            .iter()
            .find(|agent| agent.definition.id == "claude")
            .unwrap();
        assert!(claude.overridden);
        assert_eq!(claude.definition.bin, "claude");
        assert_eq!(claude.definition.name, "My Claude");
        assert!(claude.definition.aliases.contains(&"cc".to_string()));
        assert!(
            claude
                .definition
                .aliases
                .contains(&"claude-code".to_string())
        );
        assert_eq!(claude.definition.args, vec!["--verbose"]);
    }

    #[test]
    fn disabled_and_custom_agents() {
        let custom = AgentDefinition::new("mine", "Mine", "my-agent");
        let registry = resolve_registry(&[custom], &["codex".to_string()]);
        assert!(
            registry
                .iter()
                .find(|agent| agent.definition.id == "codex")
                .is_some_and(|agent| !agent.enabled)
        );
        let mine = registry
            .iter()
            .find(|agent| agent.definition.id == "mine")
            .unwrap();
        assert_eq!(mine.definition.aliases, vec!["my-agent"]);
        assert!(!mine.builtin);
    }

    #[test]
    fn catalog_has_expected_agents() {
        assert_eq!(builtin_catalog().len(), 13);
        let argv = resolve_argv(
            &AgentDefinition::new("claude", "Claude", "claude")
                .with_aliases(&["claude"])
                .with_color("#fff"),
        );
        assert_eq!(argv, vec!["claude"]);
    }
}
