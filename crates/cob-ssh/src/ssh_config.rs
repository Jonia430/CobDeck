//! Minimal parser for `~/.ssh/config`.
//!
//! Only the directives the connection form needs are understood: `Host`,
//! `HostName`, `User`, `Port` and `IdentityFile`. `Host` patterns are
//! whitespace-separated (OpenSSH does not comma-separate them), support `*`
//! and `?`, and use `!` for negation with OpenSSH's first-match-wins
//! semantics. Unknown directives are ignored so a real config file remains
//! readable.
//!
//! The desktop shell does not have to adopt this blindly: the form should call
//! [`resolve_alias`] while the user types a host and prefill the fields the
//! matching stanza provides, letting an explicit form value win.

use std::path::{Path, PathBuf};

/// Directives resolved from every matching `Host` block, first value wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshHostOptions {
    /// `HostName`, when the stanza overrides the alias.
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    /// `IdentityFile` with a leading `~/` expanded to the home directory.
    pub identity_file: Option<PathBuf>,
}

impl SshHostOptions {
    pub fn is_empty(&self) -> bool {
        self.host_name.is_none()
            && self.user.is_none()
            && self.port.is_none()
            && self.identity_file.is_none()
    }
}

#[derive(Clone, Debug)]
struct HostBlock {
    patterns: Vec<String>,
    host_name: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<PathBuf>,
}

impl HostBlock {
    fn new(patterns: Vec<String>) -> Self {
        Self {
            patterns,
            host_name: None,
            user: None,
            port: None,
            identity_file: None,
        }
    }

    fn has_values(&self) -> bool {
        self.host_name.is_some()
            || self.user.is_some()
            || self.port.is_some()
            || self.identity_file.is_some()
    }

    /// Fill only the fields the caller has not seen yet; the first obtained
    /// value wins, matching OpenSSH.
    fn apply_gaps(&self, options: &mut SshHostOptions) {
        if options.host_name.is_none() {
            options.host_name.clone_from(&self.host_name);
        }
        if options.user.is_none() {
            options.user.clone_from(&self.user);
        }
        if options.port.is_none() {
            options.port = self.port;
        }
        if options.identity_file.is_none() {
            options.identity_file.clone_from(&self.identity_file);
        }
    }
}

/// A parsed OpenSSH client config.
#[derive(Clone, Debug)]
pub struct SshConfigFile {
    /// Directives before the first `Host` line. OpenSSH applies them to every
    /// host, so they are consulted first.
    defaults: HostBlock,
    blocks: Vec<HostBlock>,
}

impl Default for SshConfigFile {
    fn default() -> Self {
        Self {
            defaults: HostBlock::new(vec!["*".to_string()]),
            blocks: Vec::new(),
        }
    }
}

impl SshConfigFile {
    /// Parse config text. Malformed lines and unknown directives are skipped.
    pub fn parse(text: &str) -> Self {
        let mut config = Self::default();
        // `None` means directives go to the global block.
        let mut current: Option<usize> = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = split_directive(line) else {
                continue;
            };
            if key.eq_ignore_ascii_case("Host") {
                config.blocks.push(HostBlock::new(
                    value.split_whitespace().map(str::to_string).collect(),
                ));
                current = Some(config.blocks.len() - 1);
                continue;
            }
            let block = match current {
                Some(index) => &mut config.blocks[index],
                None => &mut config.defaults,
            };
            match key.to_ascii_lowercase().as_str() {
                "hostname" => block.host_name = non_empty(unquote(value)),
                "user" => block.user = non_empty(unquote(value)),
                "port" => block.port = unquote(value).parse::<u16>().ok().filter(|port| *port > 0),
                "identityfile" => {
                    let value = unquote(value);
                    if !value.is_empty() {
                        block.identity_file = Some(expand_home(value));
                    }
                }
                _ => {}
            }
        }
        config
    }

    /// Read and parse a config file.
    pub fn load(path: impl AsRef<Path>) -> std::io::Result<Self> {
        Ok(Self::parse(&std::fs::read_to_string(path)?))
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && !self.defaults.has_values()
    }

    /// Resolve `alias` against the config. Returns `None` when no `Host` block
    /// matched and there are no global directives; otherwise the first value
    /// found for each directive.
    pub fn lookup(&self, alias: &str) -> Option<SshHostOptions> {
        let alias = alias.trim();
        if alias.is_empty() {
            return None;
        }
        let mut options = SshHostOptions::default();
        self.defaults.apply_gaps(&mut options);
        let mut matched = self.defaults.has_values();
        for block in &self.blocks {
            if !block_matches(&block.patterns, alias) {
                continue;
            }
            matched = true;
            block.apply_gaps(&mut options);
        }
        matched.then_some(options)
    }
}

/// The standard config path, `~/.ssh/config`.
pub fn default_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".ssh").join("config"))
}

/// Load `~/.ssh/config`. A missing or unreadable file yields `None`.
pub fn load_default() -> Option<SshConfigFile> {
    SshConfigFile::load(default_path()?).ok()
}

/// Resolve one alias against `~/.ssh/config`.
///
/// This is the form-facing entry point: when the host field contains an alias,
/// prefill `host_name`, `user`, `port` and the key path from the result, but
/// keep values the user typed explicitly.
pub fn resolve_alias(alias: &str) -> Option<SshHostOptions> {
    load_default()?.lookup(alias)
}

/// Split `Keyword value` without requiring `=`.
fn split_directive(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.splitn(2, char::is_whitespace);
    let key = parts.next()?.trim();
    if key.is_empty() {
        return None;
    }
    Some((key, parts.next().unwrap_or("").trim()))
}

/// Strip the double quotes OpenSSH allows around a value.
fn unquote(value: &str) -> &str {
    let value = value.trim();
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Expand a leading `~/` (and `%d`, OpenSSH's home-directory token).
fn expand_home(value: &str) -> PathBuf {
    let value = value.trim();
    let Some(home) = dirs::home_dir() else {
        return PathBuf::from(value);
    };
    if value == "%d" {
        return home;
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("%d/"))
    {
        return home.join(rest);
    }
    PathBuf::from(value)
}

/// Whether any positive pattern matches and no negated pattern does.
fn block_matches(patterns: &[String], alias: &str) -> bool {
    let mut positive = false;
    for pattern in patterns {
        let (negated, pattern) = match pattern.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, pattern.as_str()),
        };
        if !glob_match(pattern, alias) {
            continue;
        }
        if negated {
            return false;
        }
        positive = true;
    }
    positive
}

/// Glob match with `*` and `?`, case-insensitive because host names are.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let text: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let mut p = 0usize;
    let mut t = 0usize;
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            star_text = t;
            p += 1;
        } else if let Some(star_pattern) = star {
            p = star_pattern + 1;
            star_text += 1;
            t = star_text;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
# A comment
Host build
    HostName build.internal.example.com
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_build

Host *.example.com !bad.example.com
    User web
    IdentityFile "~/.ssh/id_web"

Host late
    HostName late.example.com
    Port 2200

Host *
    User default
"#;

    #[test]
    fn exact_alias_resolves_every_directive() {
        let config = SshConfigFile::parse(SAMPLE);
        let options = config.lookup("build").expect("alias");
        assert_eq!(
            options.host_name.as_deref(),
            Some("build.internal.example.com")
        );
        assert_eq!(options.user.as_deref(), Some("deploy"));
        assert_eq!(options.port, Some(2222));
        assert_eq!(
            options.identity_file,
            Some(dirs::home_dir().unwrap().join(".ssh").join("id_build"))
        );
    }

    #[test]
    fn wildcards_and_negation_follow_openssh_semantics() {
        let config = SshConfigFile::parse(SAMPLE);
        let options = config.lookup("App.Example.com").expect("wildcard");
        assert_eq!(options.user.as_deref(), Some("web"));

        // A negated pattern disables the block even though `*` also matches.
        let options = config.lookup("bad.example.com").expect("default block");
        assert_eq!(options.user.as_deref(), Some("default"));

        // The first matching block wins for any directive it sets; a later
        // block can only fill gaps.
        let options = config.lookup("late").expect("late");
        assert_eq!(options.host_name.as_deref(), Some("late.example.com"));
        assert_eq!(options.port, Some(2200));
        assert_eq!(options.user.as_deref(), Some("default"));
    }

    #[test]
    fn the_first_obtained_value_wins() {
        let config = SshConfigFile::parse(
            "Host web\n    User first\nHost web\n    User second\n    Port 2200\n",
        );
        let options = config.lookup("web").expect("alias");
        assert_eq!(options.user.as_deref(), Some("first"));
        assert_eq!(options.port, Some(2200));
    }

    #[test]
    fn unknown_directives_and_malformed_lines_are_ignored() {
        let config = SshConfigFile::parse(
            "Host web\n    ProxyJump jump\n    Port not-a-port\n    User dev\n    nonsense\n",
        );
        let options = config.lookup("web").expect("alias");
        assert_eq!(options.user.as_deref(), Some("dev"));
        assert_eq!(options.port, None);
    }

    #[test]
    fn an_unmatched_alias_returns_none() {
        let config = SshConfigFile::parse("Host build\n    User deploy\n");
        assert!(config.lookup("other").is_none());
        assert!(config.lookup("").is_none());
    }

    #[test]
    fn directives_before_the_first_host_apply_globally() {
        let config = SshConfigFile::parse(
            "User global\nPort 2022\nHost web\n    HostName web.example.com\n",
        );
        let options = config.lookup("web").expect("alias");
        assert_eq!(options.user.as_deref(), Some("global"));
        assert_eq!(options.port, Some(2022));
        assert_eq!(options.host_name.as_deref(), Some("web.example.com"));

        // A config that only has global directives still matches any host.
        let config = SshConfigFile::parse("User global\n");
        assert_eq!(
            config.lookup("anything").and_then(|options| options.user),
            Some("global".to_string())
        );
    }

    #[test]
    fn glob_matcher_handles_question_and_backtracking() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("web-?", "web-1"));
        assert!(!glob_match("web-?", "web-12"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(glob_match("*.example.com", "Host.EXAMPLE.com"));
        assert!(!glob_match("web-?", "web-"));
        assert!(!glob_match("", "x"));
        assert!(glob_match("", ""));
    }
}
