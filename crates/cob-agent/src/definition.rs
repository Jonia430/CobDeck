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
    /// Canonical (English) display label. Built-in entries all carry one.
    pub name: String,
    /// Optional Chinese display label. The UI picks between the two with
    /// [`AgentDefinition::localized_name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_zh: Option<String>,
    pub bin: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Path fragments that identify the agent when a script host runs it, for
    /// example `@earendil-works/pi-coding-agent` for the npm `pi` package.
    /// Process attribution matches these against the whole command line, so a
    /// `node …/dist/bundle/cli.js` launch still finds the agent.
    #[serde(default)]
    pub packages: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Canonical (English) one-line description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional Chinese one-line description. The UI picks between the two
    /// with [`AgentDefinition::localized_description`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_zh: Option<String>,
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
            name_zh: None,
            bin: bin.into(),
            aliases: Vec::new(),
            packages: Vec::new(),
            args: Vec::new(),
            launch: None,
            env: BTreeMap::new(),
            description: None,
            description_zh: None,
            color: None,
            icon: None,
            enabled: true,
        }
    }

    pub fn with_aliases(mut self, aliases: &[&str]) -> Self {
        self.aliases = aliases.iter().map(|alias| (*alias).to_string()).collect();
        self
    }

    /// Package/path fragments for script-host attribution (npm packages,
    /// `node_modules` directories, and similar).
    pub fn with_packages(mut self, packages: &[&str]) -> Self {
        self.packages = packages
            .iter()
            .map(|package| (*package).to_string())
            .collect();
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

    /// Set both localized labels at once (catalog entries carry both).
    pub fn with_localized(mut self, name_zh: &str, description_zh: &str) -> Self {
        self.name_zh = Some(name_zh.to_string());
        self.description_zh = Some(description_zh.to_string());
        self
    }

    /// The label to paint for the UI language: the Chinese translation when
    /// `zh` is true and the definition carries one, the canonical English name
    /// otherwise. User definitions without translations keep their own name.
    pub fn localized_name(&self, zh: bool) -> &str {
        if zh {
            self.name_zh.as_deref().unwrap_or(&self.name)
        } else {
            &self.name
        }
    }

    /// The description to paint for the UI language. Falls back to the English
    /// description (which is itself optional) when no Chinese one exists.
    pub fn localized_description(&self, zh: bool) -> Option<&str> {
        if zh {
            self.description_zh
                .as_deref()
                .or(self.description.as_deref())
        } else {
            self.description.as_deref()
        }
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
    Color,
    Icon,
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
            Self::Color => "color",
            Self::Icon => "icon",
        }
    }
}

impl std::fmt::Display for AgentField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Agent id pattern, built from [`AGENT_LIMITS::id`] so the constant is the
/// single cap: changing it changes the regex.
fn id_re(max: usize) -> Regex {
    Regex::new(&format!(
        r"^[a-z0-9][a-z0-9._-]{{0,{}}}$",
        max.saturating_sub(1)
    ))
    .expect("valid id regex")
}

/// Environment key pattern, built from [`AGENT_LIMITS::env_key`].
fn env_key_re(max: usize) -> Regex {
    Regex::new(&format!(
        r"^[A-Za-z_][A-Za-z0-9_]{{0,{}}}$",
        max.saturating_sub(1)
    ))
    .expect("valid env key regex")
}

static ID_RE: LazyLock<Regex> = LazyLock::new(|| id_re(AGENT_LIMITS.id));
static ENV_KEY_RE: LazyLock<Regex> = LazyLock::new(|| env_key_re(AGENT_LIMITS.env_key));
/// Exactly the forms the renderer's `parse_hex_color` understands.
static COLOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$").expect("valid color regex")
});
// No backslash: POSIX shells treat it as an escape, so a token containing one
// must be single-quoted. PowerShell/cmd are fine with the quoted form too.
static SAFE_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_@%+=:,./-]+$").expect("valid safe token regex"));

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
    let name_zh = match input.name_zh.as_deref() {
        Some(value) if !value.trim().is_empty() => {
            Some(clean_string(value, AGENT_LIMITS.name).ok_or(AgentField::Name)?)
        }
        _ => None,
    };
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

    // Package fragments are optional and user-editable through JSON; bad
    // entries are dropped rather than rejecting the whole agent.
    let mut packages = Vec::new();
    for package in &input.packages {
        let trimmed = package.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > 120
            || has_control(trimmed)
            || packages.iter().any(|existing| existing == trimmed)
        {
            continue;
        }
        packages.push(trimmed.to_string());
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
    let description_zh = match input.description_zh.as_deref() {
        Some(value) if !value.trim().is_empty() => {
            if value.chars().count() > AGENT_LIMITS.description {
                return Err(AgentField::Description);
            }
            Some(value.trim().to_string())
        }
        _ => None,
    };

    let color = match input
        .color
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) if COLOR_RE.is_match(value) => value.to_string(),
        // Silently substituting the default hid a broken custom agent; the
        // settings form needs to point at the invalid field.
        Some(_) => return Err(AgentField::Color),
        None => DEFAULT_AGENT_COLOR.to_string(),
    };
    let icon = match input
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) if value.chars().count() <= AGENT_LIMITS.icon && !has_control(value) => {
            Some(value.to_string())
        }
        Some(_) => return Err(AgentField::Icon),
        None => None,
    };

    Ok(AgentDefinition {
        id,
        name,
        name_zh,
        bin,
        aliases,
        packages,
        args,
        launch,
        env,
        description,
        description_zh,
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
                quote_cmd_token(token)
            }
        }
    }
}

/// Quote one token for `cmd.exe`.
///
/// Double quotes alone do **not** stop `%VAR%` or `!VAR!` expansion, because
/// the variable is expanded before the quotes are interpreted. The sigil is
/// therefore moved outside the quotes (`"a%FOO%b"` becomes `"a"%"FOO"%"b"`):
/// cmd concatenates the adjacent quoted segments, but a `%`/`!` that is not
/// adjacent to a valid variable name is literal. Verified against cmd.exe with
/// `%VAR%`, `%VAR%` alone, `!VAR!` and mixed tokens, with delayed expansion on
/// and off, arriving intact as a program argument.
fn quote_cmd_token(token: &str) -> String {
    let mut quoted = String::with_capacity(token.len() + 2);
    quoted.push('"');
    for ch in token.chars() {
        match ch {
            // The cmd convention for a literal quote inside a quoted token.
            '"' => quoted.push_str("\"\""),
            '%' | '!' => {
                quoted.push('"');
                quoted.push(ch);
                quoted.push('"');
            }
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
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
            version: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRef {
    pub id: String,
    pub name: String,
    pub command: String,
    pub color: String,
    /// Best-effort version of the running client. `None` means it has not been
    /// established yet; version-constrained manifests must not be selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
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
            version: None,
        }
    }

    pub fn with_version(mut self, version: Option<String>) -> Self {
        self.version = version;
        self
    }
}

/// One built-in entry: the canonical English label/description plus the
/// Chinese pair, so the UI can render either language through
/// [`AgentDefinition::localized_name`] / [`AgentDefinition::localized_description`].
fn catalog_entry(
    id: &str,
    name: &str,
    name_zh: &str,
    command: &str,
    aliases: &[&str],
    description: &str,
    description_zh: &str,
    color: &str,
) -> AgentDefinition {
    AgentDefinition::new(id, name, command)
        .with_aliases(aliases)
        .with_description(description)
        .with_localized(name_zh, description_zh)
        .with_color(color)
}

/// Built-in catalog for the agents CobDeck actively supports. Users can still
/// disable entries or override display/args/env, or add a custom definition;
/// the bundled demo binary is deliberately not listed.
pub fn builtin_catalog() -> Vec<AgentDefinition> {
    let mut catalog = vec![
        catalog_entry(
            "claude",
            "Claude Code",
            "Claude Code",
            "claude",
            &["claude", "claude-code"],
            "Anthropic's terminal coding agent",
            "Anthropic 的终端编程 Agent",
            "#d97757",
        )
        .with_packages(&["@anthropic-ai/claude-code"]),
        catalog_entry(
            "codex",
            "Codex",
            "Codex",
            "codex",
            &["codex"],
            "OpenAI Codex command-line agent",
            "OpenAI Codex 命令行 Agent",
            "#9ae6b4",
        )
        .with_packages(&["@openai/codex"]),
        catalog_entry(
            "copilot",
            "GitHub Copilot CLI",
            "GitHub Copilot CLI",
            "copilot",
            &["copilot", "github-copilot", "ghcs"],
            "GitHub's official command-line agent",
            "GitHub 官方命令行 Agent",
            "#a5b4fc",
        ),
        catalog_entry(
            "cursor",
            "Cursor Agent CLI",
            "Cursor Agent CLI",
            "cursor-agent",
            &["cursor-agent"],
            "Cursor's command-line agent",
            "Cursor 的命令行 Agent",
            "#7de0ff",
        ),
        catalog_entry(
            "opencode",
            "OpenCode",
            "OpenCode",
            "opencode",
            &["opencode", "open-code"],
            "Open-source terminal agent",
            "开源终端 Agent",
            "#c0a4ff",
        )
        .with_packages(&["opencode-ai"]),
        catalog_entry(
            "pi",
            "Pi",
            "Pi",
            "pi",
            &["pi"],
            "Pi terminal coding agent",
            "Pi 终端编程 Agent",
            "#c084fc",
        )
        .with_packages(&["@earendil-works/pi-coding-agent", "pi-coding-agent"]),
        catalog_entry(
            "devin",
            "Devin CLI",
            "Devin CLI",
            "devin",
            &["devin", "devin-cli"],
            "Devin command-line agent",
            "Devin 命令行 Agent",
            "#60a5fa",
        ),
        catalog_entry(
            "kimi",
            "Kimi Code CLI",
            "Kimi Code CLI",
            "kimi",
            &["kimi", "kimi-code"],
            "Moonshot Kimi command-line agent",
            "Moonshot Kimi 命令行 Agent",
            "#f472b6",
        ),
        catalog_entry(
            "kilo",
            "Kilo Code CLI",
            "Kilo Code CLI",
            "kilo",
            &["kilo", "kilo-code"],
            "Kilo Code command-line agent",
            "Kilo Code 命令行 Agent",
            "#34d399",
        ),
        catalog_entry(
            "hermes",
            "Hermes Agent",
            "Hermes Agent",
            "hermes",
            &["hermes", "hermes-agent"],
            "Hermes terminal agent",
            "Hermes 终端 Agent",
            "#fbbf24",
        ),
        catalog_entry(
            "qoder",
            "Qoder CLI",
            "Qoder CLI",
            "qodercli",
            &["qodercli", "qoder"],
            "Qoder command-line agent",
            "Qoder 命令行 Agent",
            "#38bdf8",
        ),
        catalog_entry(
            "qwen",
            "Qwen Code",
            "Qwen Code",
            "qwen",
            &["qwen", "qwen-code"],
            "Qwen command-line agent",
            "Qwen 命令行 Agent",
            "#7aa2f7",
        ),
        catalog_entry(
            "mastracode",
            "MastraCode",
            "MastraCode",
            "mastracode",
            &["mastracode"],
            "MastraCode terminal agent",
            "MastraCode 终端 Agent",
            "#f87171",
        ),
        catalog_entry(
            "grok",
            "Grok CLI",
            "Grok CLI",
            "grok",
            &["grok", "grok-build"],
            "xAI Grok command-line agent",
            "xAI Grok 命令行 Agent",
            "#e5e7eb",
        ),
        catalog_entry(
            "antigravity",
            "Antigravity CLI",
            "Antigravity CLI",
            "agy",
            &["agy", "antigravity", "antigravity-cli"],
            "Google Antigravity command-line agent",
            "Google Antigravity 命令行 Agent",
            "#a78bfa",
        ),
        catalog_entry(
            "amp",
            "Amp",
            "Amp",
            "amp",
            &["amp", "amp-local"],
            "Sourcegraph Amp",
            "Sourcegraph Amp 终端 Agent",
            "#ff9b9b",
        ),
        catalog_entry(
            "kiro",
            "Kiro CLI",
            "Kiro CLI",
            "kiro-cli",
            &["kiro-cli", "kiro"],
            "Amazon Kiro command-line agent",
            "Amazon Kiro 命令行 Agent",
            "#fb923c",
        ),
        catalog_entry(
            "gemini",
            "Gemini CLI",
            "Gemini CLI",
            "gemini",
            &["gemini"],
            "Google Gemini command-line agent",
            "Google Gemini 命令行 Agent",
            "#7cc4ff",
        ),
        catalog_entry(
            "cline",
            "Cline",
            "Cline",
            "cline",
            &["cline"],
            "Cline command-line agent",
            "Cline 命令行 Agent",
            "#22d3ee",
        ),
        catalog_entry(
            "command-code",
            "Command Code",
            "Command Code",
            "command-code",
            &["command-code", "cmdc"],
            "Command Code terminal agent",
            "Command Code 终端 Agent",
            "#c8f56a",
        ),
        catalog_entry(
            "muse",
            "Muse Code",
            "Muse Code",
            "muse",
            &["muse", "muse-code", "muse-cli"],
            "Muse command-line agent",
            "Muse 命令行 Agent",
            "#e879f9",
        ),
    ];
    // Keep these ordinary definitions in the same registry as the original
    // entries. PATH discovery, process attribution and the launcher must agree.
    for (id, name, bin, aliases) in [
        ("opencode2", "OpenCode 2", "opencode2", &[][..]),
        ("omp", "OMP", "omp", &[]),
        ("prime-agent", "Prime Agent", "prime-agent", &[]),
        ("ante", "Ante", "ante", &[]),
        ("aider", "Aider", "aider", &[]),
        ("goose", "Goose", "goose", &[]),
        ("crush", "Charm Crush", "crush", &[]),
        ("auggie", "Auggie", "auggie", &[]),
        ("autohand", "Autohand", "autohand", &[]),
        ("codebuddy", "CodeBuddy", "codebuddy", &["cbc"]),
        ("codebuff", "Codebuff", "codebuff", &[]),
        ("freebuff", "Freebuff", "freebuff", &[]),
        ("dsh", "DeepSeek Harness", "dsh", &["dsh-tui"]),
        ("reasonix", "Reasonix", "reasonix", &[]),
        ("zcode", "ZCode", "zcode", &["zcode-cli"]),
        ("continue", "Continue", "cn", &[]),
        ("droid", "Factory Droid", "droid", &[]),
        ("mistral-vibe", "Mistral Vibe", "vibe", &[]),
        ("minimax", "MiniMax Code", "mcode", &["minimax-code"]),
        ("mimo", "MiMo Code", "mimo", &[]),
        ("qoder-cn", "Qoder CLI CN", "qoderclicn", &["qodercn"]),
        ("rovo", "Rovo Dev", "acli", &[]),
        ("openclaw", "OpenClaw", "openclaw", &[]),
        ("trae", "Trae", "traecli", &[]),
        ("openclaude", "OpenClaude", "openclaude", &[]),
        ("jcode", "JCode", "jcode", &[]),
    ] {
        let mut names = vec![bin];
        names.extend_from_slice(aliases);
        catalog.push(catalog_entry(
            id, name, name, bin, &names,
            &format!("{name} command-line agent"),
            &format!("{name} 命令行 Agent"),
            DEFAULT_AGENT_COLOR,
        ));
    }
    catalog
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
            if user.name_zh.is_some() {
                existing.definition.name_zh = user.name_zh.clone();
            }
            existing.definition.bin = builtin_command;
            existing.definition.aliases = aliases;
            for package in &user.packages {
                if !existing.definition.packages.contains(package) {
                    existing.definition.packages.push(package.clone());
                }
            }
            existing.definition.args = user.args.clone();
            existing.definition.launch = user.launch.clone();
            existing.definition.env = user.env.clone();
            if user.description.is_some() {
                existing.definition.description = user.description.clone();
            }
            if user.description_zh.is_some() {
                existing.definition.description_zh = user.description_zh.clone();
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
        // A backslash is an escape in POSIX shells, so it must be quoted.
        assert_eq!(
            quote_shell_token(r"C:\tools\claude", ShellKind::Posix),
            r"'C:\tools\claude'"
        );
    }

    /// cmd.exe expands `%VAR%` and `!VAR!` even inside double quotes, so the
    /// sigil is moved outside the quotes; adjacent quoted segments concatenate
    /// back into one argument.
    #[test]
    fn cmd_quoting_moves_expansion_sigils_outside_the_quotes() {
        assert_eq!(
            quote_shell_token("100%done", ShellKind::Cmd),
            "\"100\"%\"done\""
        );
        assert_eq!(
            quote_shell_token("hi!there", ShellKind::Cmd),
            "\"hi\"!\"there\""
        );
        assert_eq!(
            quote_shell_token("%PATH%", ShellKind::Cmd),
            "\"\"%\"PATH\"%\"\""
        );
        // A spaced token keeps the quotes and the segmentation.
        assert_eq!(
            quote_shell_token("a b%FOO%c", ShellKind::Cmd),
            "\"a b\"%\"FOO\"%\"c\""
        );
        // Plain tokens stay bare.
        assert_eq!(quote_shell_token("plain", ShellKind::Cmd), "plain");
        assert_eq!(quote_shell_token("100%", ShellKind::Cmd), "\"100\"%\"\"");
        // POSIX shells do not expand `%`, so the token stays bare there.
        assert_eq!(quote_shell_token("100%done", ShellKind::Posix), "100%done");
        // `!` is history expansion in an interactive POSIX shell: quoted.
        assert_eq!(
            quote_shell_token("hi!there", ShellKind::Posix),
            "'hi!there'"
        );
        // A backslash still forces single quotes on the POSIX path.
        assert_eq!(
            quote_shell_token(r"C:\tools\claude", ShellKind::Posix),
            r"'C:\tools\claude'"
        );
    }

    #[test]
    fn id_and_env_key_limits_come_from_the_limits_struct() {
        // A small local limit proves the regex is built from its parameter,
        // not from a hardcoded width.
        assert!(id_re(5).is_match("abcde"));
        assert!(!id_re(5).is_match("abcdef"));
        assert!(env_key_re(4).is_match("A123"));
        assert!(!env_key_re(4).is_match("A1234"));

        // The shipped limits are the ones validation enforces.
        let longest_id = format!("a{}", "b".repeat(AGENT_LIMITS.id - 1));
        assert!(validate_definition(AgentDefinition::new(longest_id.clone(), "N", "n")).is_ok());
        let too_long = format!("a{}", "b".repeat(AGENT_LIMITS.id));
        assert_eq!(
            validate_definition(AgentDefinition::new(too_long, "N", "n")).unwrap_err(),
            AgentField::Id
        );

        let mut definition = AgentDefinition::new("test", "N", "n");
        let longest_key = format!("A{}", "0".repeat(AGENT_LIMITS.env_key - 1));
        definition.env.insert(longest_key, "v".into());
        assert!(validate_definition(definition).is_ok());
        let mut definition = AgentDefinition::new("test", "N", "n");
        let too_long_key = format!("A{}", "0".repeat(AGENT_LIMITS.env_key));
        definition.env.insert(too_long_key, "v".into());
        assert_eq!(
            validate_definition(definition).unwrap_err(),
            AgentField::Env
        );
    }

    #[test]
    fn builtin_catalog_carries_both_languages() {
        for agent in builtin_catalog() {
            assert!(agent.name_zh.is_some(), "{} has no Chinese label", agent.id);
            assert!(
                agent.description.is_some(),
                "{} has no English description",
                agent.id
            );
            assert!(
                agent.description_zh.is_some(),
                "{} has no Chinese description",
                agent.id
            );
            assert_eq!(agent.localized_name(false), agent.name);
            assert_eq!(
                agent.localized_name(true),
                agent.name_zh.as_deref().expect("zh label")
            );
            assert_eq!(
                agent.localized_description(true),
                agent.description_zh.as_deref()
            );
        }

        let claude = builtin_catalog()
            .into_iter()
            .find(|agent| agent.id == "claude")
            .expect("claude");
        assert_ne!(
            claude.description, claude.description_zh,
            "the two languages must actually differ"
        );

        // A user definition without translations keeps its own label and falls
        // back to the English description.
        let mut custom = AgentDefinition::new("mine", "Mine", "mine");
        assert_eq!(custom.localized_name(true), "Mine");
        assert_eq!(custom.localized_description(true), None);
        custom.description = Some("My agent".to_string());
        assert_eq!(custom.localized_description(true), Some("My agent"));
    }

    #[test]
    fn validation_keeps_localized_fields() {
        let mut definition = AgentDefinition::new("test", "Test", "test");
        definition.name_zh = Some("测试".to_string());
        definition.description_zh = Some("测试描述".to_string());
        let validated = validate_definition(definition).expect("valid");
        assert_eq!(validated.name_zh.as_deref(), Some("测试"));
        assert_eq!(validated.description_zh.as_deref(), Some("测试描述"));

        let mut broken = AgentDefinition::new("test", "Test", "test");
        broken.name_zh = Some("bad\u{7}label".to_string());
        assert_eq!(validate_definition(broken).unwrap_err(), AgentField::Name);
    }

    #[test]
    fn invalid_color_and_icon_are_reported() {
        let mut definition = AgentDefinition::new("test", "Test", "test");
        definition.color = Some("not-a-color".into());
        assert_eq!(
            validate_definition(definition).unwrap_err(),
            AgentField::Color
        );

        let mut definition = AgentDefinition::new("test", "Test", "test");
        definition.icon = Some("a\u{7}b".into());
        assert_eq!(
            validate_definition(definition).unwrap_err(),
            AgentField::Icon
        );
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
        let catalog = builtin_catalog();
        let ids: HashSet<_> = catalog.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(catalog.len(), ids.len(), "duplicate built-in agent ids");
        let argv = resolve_argv(
            &AgentDefinition::new("claude", "Claude", "claude")
                .with_aliases(&["claude"])
                .with_color("#fff"),
        );
        assert_eq!(argv, vec!["claude"]);
    }

    /// Keep the built-in catalog to the agents CobDeck actively supports; the
    /// bundled demo is a development fixture, not an agent users pick from.
    #[test]
    fn catalog_contains_supported_agents() {
        let catalog = builtin_catalog();
        let ids: Vec<&str> = catalog.iter().map(|agent| agent.id.as_str()).collect();
        for id in [
            "claude",
            "codex",
            "copilot",
            "cursor",
            "opencode",
            "pi",
            "devin",
            "kimi",
            "kilo",
            "hermes",
            "qoder",
            "qwen",
            "mastracode",
            "grok",
            "antigravity",
            "amp",
            "kiro",
            "gemini",
            "cline",
            "command-code",
            "muse",
        ] {
            assert!(ids.contains(&id), "catalog is missing {id}");
        }
        assert!(!ids.contains(&cob_brand::DEMO_AGENT));
    }
}
