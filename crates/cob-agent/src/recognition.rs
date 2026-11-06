//! Command-line recognition for process-tree detection.
//!
//! A shell wrapper such as `sh -c 'claude'` or `cmd /c claude.exe` carries the
//! agent name in its command line. Parsing is deliberately conservative: it
//! strips env assignments and common wrappers, then matches the executable
//! against the registry.

use std::path::Path;

use crate::definition::{AgentRef, RegistryAgent, tokenize_args};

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
    // `npx @scope/pkg` / `bunx @scope/pkg` names the package rather than a
    // binary, so the registered package fragments have to be compared too.
    let package_match = definition.packages.iter().any(|package| {
        let package = package.to_ascii_lowercase();
        let package_base = package.rsplit(['/', '\\']).next().unwrap_or(&package);
        package == raw || package_base == base
    });
    if package_match {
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
                index = skip_env_arguments(tokens, index + 1);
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

/// Skip `env`'s own arguments (`-i`, `-u NAME`, `--chdir=DIR`, …) so the
/// command after them is still recognized (`env -i claude`).
fn skip_env_arguments(tokens: &[String], mut index: usize) -> usize {
    while index < tokens.len() {
        let token = tokens[index].as_str();
        if is_env_assignment(token) {
            index += 1;
            continue;
        }
        match token {
            "--" => return index + 1,
            // Options that consume a separate argument.
            "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string" => index += 2,
            _ if token.starts_with('-') && token.len() > 1 => index += 1,
            _ => return index,
        }
    }
    index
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
    fn an_npx_package_name_matches_the_registered_package() {
        let registry = resolve_registry(&[], &[]);
        assert_eq!(
            recognize_command("npx -y @earendil-works/pi-coding-agent", &registry)
                .map(|agent| agent.id)
                .as_deref(),
            Some("pi")
        );
        assert_eq!(
            recognize_command("pi", &registry)
                .map(|agent| agent.id)
                .as_deref(),
            Some("pi")
        );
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
    fn env_options_do_not_hide_the_agent() {
        let registry = registry();
        for line in [
            "env -i claude",
            "env -u FOO claude",
            "env --unset=FOO claude",
            "env -C /tmp claude",
        ] {
            assert_eq!(
                recognize_command(line, &registry)
                    .map(|agent| agent.id)
                    .as_deref(),
                Some("claude"),
                "{line}"
            );
        }
    }

    #[test]
    fn ignores_non_commands() {
        let registry = registry();
        assert!(recognize_command("echo claude", &registry).is_none());
        assert!(recognize_command("git status", &registry).is_none());
    }
}
