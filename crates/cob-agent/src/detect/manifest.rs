//! Versioned, hot-reloadable screen-detection manifests.
//!
//! Built-in rules live in TOML files under `crates/cob-agent/manifests/` and
//! are embedded only as the offline fallback. Multiple files may target the
//! same agent when their optional client-version conditions are disjoint.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use semver::{Version, VersionReq};
use serde::Deserialize;

use super::{Screen, ScreenDetection, ScreenState};

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_ENGINE_VERSION: u32 = 1;
pub const MANIFEST_RELOAD_INTERVAL: Duration = Duration::from_secs(1);

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_RULES: usize = 128;
const MAX_GATES: usize = 512;
const MAX_GATE_DEPTH: usize = 16;
const MAX_PATTERN_CHARS: usize = 4096;
const MAX_SCAN_DEPTH: usize = 8;

const BUILTIN_MANIFESTS: &[&str] = &[
    include_str!("../../manifests/claude.toml"),
    include_str!("../../manifests/codex.toml"),
    include_str!("../../manifests/gemini.toml"),
    include_str!("../../manifests/opencode.toml"),
    include_str!("../../manifests/cursor.toml"),
    include_str!("../../manifests/amp.toml"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestSource {
    Builtin,
    Override(PathBuf),
}

impl ManifestSource {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Override(_) => "override",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestMatchKind {
    ExactVersion,
    VersionRange,
    Generic,
}

impl ManifestMatchKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ExactVersion => "exact_version",
            Self::VersionRange => "version_range",
            Self::Generic => "generic",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestInfo {
    /// Unique id of the selected manifest. One agent may have several.
    pub id: String,
    /// Agent id this manifest belongs to.
    pub agent_id: String,
    /// Manifest revision, not the Agent client version.
    pub version: u32,
    pub source: ManifestSource,
    pub selected_for_version: Option<String>,
    pub match_kind: ManifestMatchKind,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestIssue {
    ClientVersionUnknown {
        constrained: Vec<String>,
    },
    NoMatchingVersion {
        version: String,
        available: Vec<String>,
    },
    ConflictingManifests {
        ids: Vec<String>,
    },
}

impl fmt::Display for ManifestIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientVersionUnknown { constrained } => write!(
                f,
                "client version is unknown; version-constrained manifests are not applicable: {}",
                constrained.join(", ")
            ),
            Self::NoMatchingVersion { version, available } => write!(
                f,
                "no manifest applies to client version {version}; available: {}",
                available.join(", ")
            ),
            Self::ConflictingManifests { ids } => {
                write!(f, "multiple manifests match equally: {}", ids.join(", "))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestResolution {
    Selected(ManifestInfo),
    Unavailable {
        agent_id: String,
        client_version: Option<String>,
        issue: ManifestIssue,
    },
    NotConfigured,
}

#[derive(Clone, Debug)]
enum Applies {
    Generic,
    Exact(Vec<Version>),
    Range(VersionReq),
}

impl Applies {
    fn compile(agent_versions: Vec<String>, applies_to: Option<String>) -> Result<Self, String> {
        if !agent_versions.is_empty() && applies_to.is_some() {
            return Err(
                "agent_versions and applies_to are mutually exclusive; use one form".to_string(),
            );
        }
        if !agent_versions.is_empty() {
            let mut versions = agent_versions
                .into_iter()
                .map(|value| {
                    Version::parse(value.trim())
                        .map_err(|error| format!("invalid agent version {value:?}: {error}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            versions.sort();
            versions.dedup();
            return Ok(Self::Exact(versions));
        }
        if let Some(requirement) = applies_to {
            let requirement = VersionReq::parse(requirement.trim())
                .map_err(|error| format!("invalid applies_to requirement: {error}"))?;
            return Ok(Self::Range(requirement));
        }
        Ok(Self::Generic)
    }

    fn match_kind(&self, version: Option<&Version>) -> Option<ManifestMatchKind> {
        match self {
            Self::Generic => Some(ManifestMatchKind::Generic),
            Self::Exact(versions) => version
                .filter(|version| versions.contains(version))
                .map(|_| ManifestMatchKind::ExactVersion),
            Self::Range(requirement) => version
                .filter(|version| requirement.matches(version))
                .map(|_| ManifestMatchKind::VersionRange),
        }
    }

    fn is_constrained(&self) -> bool {
        !matches!(self, Self::Generic)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Profile {
    manifest_id: String,
    agent_id: String,
    revision: u32,
    aliases: Vec<String>,
    applies: Applies,
    selection_priority: u16,
    source: ManifestSource,
    rules: Vec<CompiledRule>,
}

impl Profile {
    fn detect(&self, screen: &Screen) -> Option<ScreenDetection> {
        let mut best: Option<&CompiledRule> = None;
        for rule in &self.rules {
            if rule.matches(screen) && best.is_none_or(|current| rule.priority > current.priority) {
                best = Some(rule);
            }
        }
        best.map(|rule| ScreenDetection {
            state: rule.state,
            rule: rule.id.clone(),
            visible_idle: rule.visible_idle && rule.state == ScreenState::Idle,
            visible_blocker: rule.visible_blocker && rule.state == ScreenState::Blocked,
            visible_working: rule.visible_working && rule.state == ScreenState::Working,
        })
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.agent_id.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
}

#[derive(Clone, Debug)]
struct CompiledRule {
    id: String,
    state: ScreenState,
    priority: u16,
    region: Region,
    visible_idle: bool,
    visible_blocker: bool,
    visible_working: bool,
    gate: CompiledGate,
}

impl CompiledRule {
    fn matches(&self, screen: &Screen) -> bool {
        let text = self.region.text(screen);
        self.gate.matches(text.as_ref())
    }
}

#[derive(Clone, Copy, Debug)]
enum Region {
    Whole,
    Title,
    Bottom(usize),
    Top(usize),
    AfterLastRule,
    PromptBoxBody,
}

impl Region {
    fn parse(value: &str) -> Result<Self, String> {
        let trimmed = value.trim();
        match trimmed {
            "whole" => Ok(Self::Whole),
            "title" => Ok(Self::Title),
            "after_last_rule" => Ok(Self::AfterLastRule),
            "prompt_box_body" => Ok(Self::PromptBoxBody),
            _ => {
                for (prefix, constructor) in [
                    ("bottom(", Self::Bottom as fn(usize) -> Self),
                    ("top(", Self::Top as fn(usize) -> Self),
                ] {
                    if let Some(count) = trimmed
                        .strip_prefix(prefix)
                        .and_then(|rest| rest.strip_suffix(')'))
                        .and_then(|rest| rest.parse::<usize>().ok())
                    {
                        if count > 0 && count <= u16::MAX as usize {
                            return Ok(constructor(count));
                        }
                    }
                }
                Err(format!(
                    "region must be whole, title, top(n), bottom(n), after_last_rule, or prompt_box_body; got {trimmed:?}"
                ))
            }
        }
    }

    fn text<'a>(&self, screen: &'a Screen) -> Cow<'a, str> {
        match self {
            Self::Whole => Cow::Owned(screen.lines.join("\n")),
            Self::Title => Cow::Borrowed(&screen.title),
            Self::Bottom(count) => Cow::Owned(bottom_non_empty_lines(&screen.lines, *count)),
            Self::Top(count) => Cow::Owned(top_non_empty_lines(&screen.lines, *count)),
            Self::AfterLastRule => Cow::Owned(after_last_rule(&screen.lines)),
            Self::PromptBoxBody => Cow::Owned(prompt_box_body(&screen.lines)),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct CompiledGate {
    contains: Vec<String>,
    regex: Vec<Regex>,
    line_regex: Vec<Regex>,
    all: Vec<CompiledGate>,
    any: Vec<CompiledGate>,
    not: Vec<CompiledGate>,
}

impl CompiledGate {
    fn matches(&self, text: &str) -> bool {
        let lower = text.to_lowercase();
        self.matches_lower(text, &lower)
    }

    fn matches_lower(&self, text: &str, lower: &str) -> bool {
        self.contains.iter().all(|needle| lower.contains(needle))
            && self.regex.iter().all(|pattern| pattern.is_match(text))
            && self
                .line_regex
                .iter()
                .all(|pattern| text.lines().any(|line| pattern.is_match(line)))
            && self.all.iter().all(|gate| gate.matches_lower(text, lower))
            && (self.any.is_empty() || self.any.iter().any(|gate| gate.matches_lower(text, lower)))
            && !self.not.iter().any(|gate| gate.matches_lower(text, lower))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    schema_version: u32,
    /// Agent id. Kept as `id` for compatibility with the first manifest
    /// schema, where one manifest per agent was stored.
    id: String,
    #[serde(default)]
    manifest_id: Option<String>,
    version: u32,
    min_engine_version: u32,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    agent_versions: Vec<String>,
    #[serde(default)]
    applies_to: Option<String>,
    #[serde(default)]
    selection_priority: u16,
    rules: Vec<ManifestRule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestRule {
    id: String,
    state: ManifestState,
    priority: u16,
    region: String,
    #[serde(default)]
    visible_idle: bool,
    #[serde(default)]
    visible_blocker: bool,
    #[serde(default)]
    visible_working: bool,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    regex: Vec<String>,
    #[serde(default)]
    line_regex: Vec<String>,
    #[serde(default)]
    all: Vec<GateSpec>,
    #[serde(default)]
    any: Vec<GateSpec>,
    #[serde(default, rename = "not")]
    not_gate: Vec<GateSpec>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ManifestState {
    Working,
    Blocked,
    Idle,
    Skip,
}

impl From<ManifestState> for ScreenState {
    fn from(value: ManifestState) -> Self {
        match value {
            ManifestState::Working => Self::Working,
            ManifestState::Blocked => Self::Blocked,
            ManifestState::Idle => Self::Idle,
            ManifestState::Skip => Self::Skip,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GateSpec {
    contains: Vec<String>,
    regex: Vec<String>,
    line_regex: Vec<String>,
    all: Vec<GateSpec>,
    any: Vec<GateSpec>,
    #[serde(rename = "not")]
    not_gate: Vec<GateSpec>,
}

impl GateSpec {
    fn has_positive_matcher(&self) -> bool {
        !self.contains.is_empty()
            || !self.regex.is_empty()
            || !self.line_regex.is_empty()
            || !self.all.is_empty()
            || !self.any.is_empty()
    }

    fn has_any_matcher(&self) -> bool {
        self.has_positive_matcher() || !self.not_gate.is_empty()
    }

    fn compile(&self, depth: &mut usize) -> Result<CompiledGate, String> {
        *depth += 1;
        if *depth > MAX_GATES {
            return Err(format!("manifest exceeds {MAX_GATES} gates"));
        }
        if self
            .contains
            .iter()
            .any(|value| value.chars().count() > MAX_PATTERN_CHARS)
            || self
                .regex
                .iter()
                .any(|value| value.chars().count() > MAX_PATTERN_CHARS)
            || self
                .line_regex
                .iter()
                .any(|value| value.chars().count() > MAX_PATTERN_CHARS)
        {
            return Err(format!(
                "manifest matcher exceeds {MAX_PATTERN_CHARS} characters"
            ));
        }
        Ok(CompiledGate {
            contains: self
                .contains
                .iter()
                .map(|value| value.to_lowercase())
                .collect(),
            regex: self
                .regex
                .iter()
                .map(|value| {
                    Regex::new(value).map_err(|error| format!("invalid regex {value:?}: {error}"))
                })
                .collect::<Result<_, _>>()?,
            line_regex: self
                .line_regex
                .iter()
                .map(|value| {
                    Regex::new(value).map_err(|error| format!("invalid regex {value:?}: {error}"))
                })
                .collect::<Result<_, _>>()?,
            all: self
                .all
                .iter()
                .map(|gate| gate.compile(depth))
                .collect::<Result<_, _>>()?,
            any: self
                .any
                .iter()
                .map(|gate| gate.compile(depth))
                .collect::<Result<_, _>>()?,
            not: self
                .not_gate
                .iter()
                .map(|gate| gate.compile(depth))
                .collect::<Result<_, _>>()?,
        })
    }
}

fn parse_profile(content: &str, source: ManifestSource) -> Result<Profile, String> {
    let file: ManifestFile =
        toml::from_str(content).map_err(|error| format!("invalid manifest TOML: {error}"))?;
    if file.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported schema_version {}; expected {MANIFEST_SCHEMA_VERSION}",
            file.schema_version
        ));
    }
    if file.min_engine_version > MANIFEST_ENGINE_VERSION {
        return Err(format!(
            "manifest requires engine {}, current engine is {MANIFEST_ENGINE_VERSION}",
            file.min_engine_version
        ));
    }
    if !valid_manifest_id(&file.id) {
        return Err(format!("invalid agent id {:?}", file.id));
    }
    if file.version == 0 {
        return Err("manifest version must be greater than zero".to_string());
    }
    let applies = Applies::compile(file.agent_versions, file.applies_to)?;
    let manifest_id = file
        .manifest_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| file.id.clone());
    if !valid_manifest_id(&manifest_id) {
        return Err(format!("invalid manifest_id {manifest_id:?}"));
    }
    if applies.is_constrained() && manifest_id == file.id {
        return Err(
            "version-constrained manifests require a unique manifest_id distinct from the agent id"
                .to_string(),
        );
    }
    if file.rules.is_empty() || file.rules.len() > MAX_RULES {
        return Err(format!(
            "manifest must contain 1..={MAX_RULES} rules, got {}",
            file.rules.len()
        ));
    }

    let mut seen = HashSet::new();
    let mut rules = Vec::with_capacity(file.rules.len());
    for rule in file.rules {
        if rule.id.trim().is_empty() || !seen.insert(rule.id.clone()) {
            return Err(format!(
                "manifest rule id {:?} is empty or duplicated",
                rule.id
            ));
        }
        let gate = GateSpec {
            contains: rule.contains,
            regex: rule.regex,
            line_regex: rule.line_regex,
            all: rule.all,
            any: rule.any,
            not_gate: rule.not_gate,
        };
        if !gate.has_any_matcher() {
            return Err(format!("rule {} has no matchers", rule.id));
        }
        let state = ScreenState::from(rule.state);
        if state == ScreenState::Skip
            && (rule.visible_idle || rule.visible_blocker || rule.visible_working)
        {
            return Err(format!(
                "skip rule {} cannot declare visible evidence",
                rule.id
            ));
        }
        let mut gates = 0;
        rules.push(CompiledRule {
            id: rule.id,
            state,
            priority: rule.priority,
            region: Region::parse(&rule.region)?,
            visible_idle: rule.visible_idle,
            visible_blocker: rule.visible_blocker,
            visible_working: rule.visible_working,
            gate: gate.compile(&mut gates)?,
        });
    }
    validate_depth(&rules)?;

    Ok(Profile {
        manifest_id,
        agent_id: file.id.to_ascii_lowercase(),
        revision: file.version,
        aliases: file
            .aliases
            .into_iter()
            .map(|alias| alias.trim().to_ascii_lowercase())
            .filter(|alias| valid_manifest_id(alias))
            .collect(),
        applies,
        selection_priority: file.selection_priority,
        source,
        rules,
    })
}

fn validate_depth(rules: &[CompiledRule]) -> Result<(), String> {
    fn gate_depth(gate: &CompiledGate, depth: usize) -> usize {
        gate.all
            .iter()
            .chain(gate.any.iter())
            .chain(gate.not.iter())
            .map(|nested| gate_depth(nested, depth + 1))
            .max()
            .unwrap_or(depth)
    }
    if rules
        .iter()
        .any(|rule| gate_depth(&rule.gate, 1) > MAX_GATE_DEPTH)
    {
        return Err(format!("manifest exceeds {MAX_GATE_DEPTH} nested gates"));
    }
    Ok(())
}

fn valid_manifest_id(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

struct BuiltinSet {
    profiles: Vec<Arc<Profile>>,
}

static BUILTINS: LazyLock<BuiltinSet> = LazyLock::new(|| BuiltinSet {
    profiles: BUILTIN_MANIFESTS
        .iter()
        .map(|content| {
            Arc::new(
                parse_profile(content, ManifestSource::Builtin)
                    .unwrap_or_else(|error| panic!("invalid bundled agent manifest: {error}")),
            )
        })
        .collect(),
});

#[derive(Clone, Debug)]
struct OverrideFile {
    signature: u64,
    profile: Option<Arc<Profile>>,
    error: Option<String>,
}

struct Registry {
    override_dir: Option<PathBuf>,
    last_scan: Option<Instant>,
    overrides: BTreeMap<PathBuf, OverrideFile>,
    active: HashMap<String, Vec<Arc<Profile>>>,
    warnings: HashMap<String, String>,
}

impl Registry {
    fn new(override_dir: Option<PathBuf>) -> Self {
        let mut registry = Self {
            override_dir,
            last_scan: None,
            overrides: BTreeMap::new(),
            active: HashMap::new(),
            warnings: HashMap::new(),
        };
        registry.rebuild_active();
        registry
    }

    fn set_override_dir(&mut self, override_dir: Option<PathBuf>) {
        if self.override_dir == override_dir {
            return;
        }
        self.override_dir = override_dir;
        self.last_scan = None;
        self.overrides.clear();
        self.rebuild_active();
    }

    fn refresh_if_due(&mut self) {
        if self
            .last_scan
            .is_some_and(|last| last.elapsed() < MANIFEST_RELOAD_INTERVAL)
        {
            return;
        }
        self.last_scan = Some(Instant::now());
        let mut paths = Vec::new();
        if let Some(dir) = self.override_dir.as_deref() {
            collect_toml_files(dir, &mut paths, 0);
        }
        paths.sort();
        let mut next = BTreeMap::new();
        for path in paths {
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
                next.insert(
                    path.clone(),
                    OverrideFile {
                        signature: 0,
                        profile: None,
                        error: Some(format!(
                            "manifest is not a file or is larger than {MAX_MANIFEST_BYTES} bytes"
                        )),
                    },
                );
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let signature = hash(&content);
            if let Some(previous) = self
                .overrides
                .get(&path)
                .filter(|previous| previous.signature == signature)
            {
                next.insert(path, previous.clone());
                continue;
            }
            let source = ManifestSource::Override(path.clone());
            let entry = match parse_profile(&content, source) {
                Ok(profile) => OverrideFile {
                    signature,
                    profile: Some(Arc::new(profile)),
                    error: None,
                },
                Err(error) => {
                    log::warn!("ignored agent manifest {}: {error}", path.display());
                    OverrideFile {
                        signature,
                        profile: None,
                        error: Some(error),
                    }
                }
            };
            next.insert(path, entry);
        }

        if signatures(&self.overrides) != signatures(&next) {
            self.overrides = next;
            self.rebuild_active();
        }
    }

    fn rebuild_active(&mut self) {
        let mut by_id: BTreeMap<String, Arc<Profile>> = BUILTINS
            .profiles
            .iter()
            .map(|profile| (profile.manifest_id.clone(), Arc::clone(profile)))
            .collect();
        let mut warnings = HashMap::new();
        for (path, entry) in &self.overrides {
            if let Some(profile) = &entry.profile {
                by_id.insert(profile.manifest_id.clone(), Arc::clone(profile));
            } else if let Some(error) = &entry.error {
                let stem = path
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if let Some(profile) = by_id
                    .values()
                    .find(|profile| profile.names().any(|name| name.eq_ignore_ascii_case(&stem)))
                {
                    warnings.insert(
                        profile.agent_id.clone(),
                        format!(
                            "ignored override {}: {error}",
                            path.file_name()
                                .and_then(|value| value.to_str())
                                .unwrap_or("manifest")
                        ),
                    );
                }
            }
        }

        self.active.clear();
        for profile in by_id.into_values() {
            for name in profile.names() {
                self.active
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .push(Arc::clone(&profile));
            }
        }
        for candidates in self.active.values_mut() {
            candidates.sort_by(|left, right| left.manifest_id.cmp(&right.manifest_id));
        }
        self.warnings = warnings;
    }

    fn resolve(&mut self, agent: &str, client_version: Option<&str>) -> ManifestResolution {
        self.refresh_if_due();
        let agent = agent.to_ascii_lowercase();
        let Some(candidates) = self.active.get(&agent) else {
            return ManifestResolution::NotConfigured;
        };
        let parsed_version = client_version.and_then(|value| Version::parse(value).ok());
        if client_version.is_some() && parsed_version.is_none() {
            return ManifestResolution::Unavailable {
                agent_id: agent,
                client_version: client_version.map(str::to_string),
                issue: ManifestIssue::ClientVersionUnknown {
                    constrained: candidates
                        .iter()
                        .filter(|profile| profile.applies.is_constrained())
                        .map(|profile| profile.manifest_id.clone())
                        .collect(),
                },
            };
        }

        let mut best: Option<(&Arc<Profile>, ManifestMatchKind, u8)> = None;
        let mut conflict = Vec::new();
        for profile in candidates {
            let Some(kind) = profile.applies.match_kind(parsed_version.as_ref()) else {
                continue;
            };
            let rank = match kind {
                ManifestMatchKind::ExactVersion => 3,
                ManifestMatchKind::VersionRange => 2,
                ManifestMatchKind::Generic => 1,
            };
            match best {
                None => best = Some((profile, kind, rank)),
                Some((current, _, current_rank))
                    if rank > current_rank
                        || (rank == current_rank
                            && (profile.selection_priority > current.selection_priority
                                || (profile.selection_priority == current.selection_priority
                                    && profile.revision > current.revision))) =>
                {
                    best = Some((profile, kind, rank));
                    conflict.clear();
                }
                Some((current, _, current_rank))
                    if rank == current_rank
                        && profile.selection_priority == current.selection_priority
                        && profile.revision == current.revision =>
                {
                    conflict.push(profile.manifest_id.clone());
                }
                _ => {}
            }
        }

        let Some((profile, kind, rank)) = best else {
            let available = candidates
                .iter()
                .map(|profile| profile.manifest_id.clone())
                .collect();
            return match client_version {
                Some(version) => ManifestResolution::Unavailable {
                    agent_id: agent,
                    client_version: Some(version.to_string()),
                    issue: ManifestIssue::NoMatchingVersion {
                        version: version.to_string(),
                        available,
                    },
                },
                None => ManifestResolution::Unavailable {
                    agent_id: agent,
                    client_version: None,
                    issue: ManifestIssue::ClientVersionUnknown {
                        constrained: available,
                    },
                },
            };
        };
        if !conflict.is_empty() {
            conflict.push(profile.manifest_id.clone());
            conflict.sort();
            conflict.dedup();
            return ManifestResolution::Unavailable {
                agent_id: agent,
                client_version: client_version.map(str::to_string),
                issue: ManifestIssue::ConflictingManifests { ids: conflict },
            };
        }

        let generic_fallback = parsed_version.is_some()
            && rank == 1
            && candidates
                .iter()
                .any(|candidate| candidate.applies.is_constrained());
        let version_unknown_with_versioned_rules = parsed_version.is_none()
            && candidates
                .iter()
                .any(|candidate| candidate.applies.is_constrained());
        let warning = version_unknown_with_versioned_rules
            .then(|| {
                "client version is unknown; using generic manifest and ignoring version-specific rules"
                    .to_string()
            })
            .or_else(|| generic_fallback
            .then(|| {
                format!(
                    "client version {} has no version-specific match; using generic manifest",
                    client_version.unwrap_or_default()
                )
            }))
            .or_else(|| self.warnings.get(&profile.agent_id).cloned());
        ManifestResolution::Selected(ManifestInfo {
            id: profile.manifest_id.clone(),
            agent_id: profile.agent_id.clone(),
            version: profile.revision,
            source: profile.source.clone(),
            selected_for_version: client_version.map(str::to_string),
            match_kind: kind,
            warning,
        })
    }

    fn select_profile(
        &mut self,
        agent: &str,
        client_version: Option<&str>,
    ) -> Option<Arc<Profile>> {
        self.refresh_if_due();
        let candidates = self.active.get(&agent.to_ascii_lowercase())?.clone();
        let parsed_version = client_version.and_then(|value| Version::parse(value).ok());
        select_profile(&candidates, parsed_version.as_ref())
    }
}

fn select_profile(
    candidates: &[Arc<Profile>],
    client_version: Option<&Version>,
) -> Option<Arc<Profile>> {
    let mut best: Option<(&Arc<Profile>, u8)> = None;
    for profile in candidates {
        let Some(kind) = profile.applies.match_kind(client_version) else {
            continue;
        };
        let rank = match kind {
            ManifestMatchKind::ExactVersion => 3,
            ManifestMatchKind::VersionRange => 2,
            ManifestMatchKind::Generic => 1,
        };
        match best {
            None => best = Some((profile, rank)),
            Some((current, current_rank))
                if rank > current_rank
                    || (rank == current_rank
                        && (profile.selection_priority > current.selection_priority
                            || (profile.selection_priority == current.selection_priority
                                && profile.revision > current.revision))) =>
            {
                best = Some((profile, rank));
            }
            _ => {}
        }
    }
    best.map(|(profile, _)| Arc::clone(profile))
}

fn collect_toml_files(dir: &Path, paths: &mut Vec<PathBuf>, depth: usize) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_toml_files(&path, paths, depth + 1);
        } else if file_type.is_file()
            && path.extension().and_then(|value| value.to_str()) == Some("toml")
        {
            paths.push(path);
        }
    }
}

fn signatures(overrides: &BTreeMap<PathBuf, OverrideFile>) -> Vec<(PathBuf, u64)> {
    overrides
        .iter()
        .map(|(path, entry)| (path.clone(), entry.signature))
        .collect()
}

fn hash(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::new(None)));

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn configure(override_dir: Option<PathBuf>) {
    registry().set_override_dir(override_dir);
}

pub(crate) fn has_profile(agent: &str, client_version: Option<&str>) -> bool {
    registry().select_profile(agent, client_version).is_some()
}

pub(crate) fn detect(
    agent: &str,
    client_version: Option<&str>,
    screen: &Screen,
) -> Option<ScreenDetection> {
    registry()
        .select_profile(agent, client_version)
        .and_then(|profile| profile.detect(screen))
}

pub fn resolve(agent: &str, client_version: Option<&str>) -> ManifestResolution {
    registry().resolve(agent, client_version)
}

fn bottom_non_empty_lines(lines: &[String], count: usize) -> String {
    let Some(start) = lines
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, line)| !line.trim().is_empty())
        .take(count)
        .last()
        .map(|(index, _)| index)
    else {
        return String::new();
    };
    lines[start..].join("\n")
}

fn top_non_empty_lines(lines: &[String], count: usize) -> String {
    let Some(end) = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .take(count)
        .last()
        .map(|(index, _)| index)
    else {
        return String::new();
    };
    lines[..=end].join("\n")
}

fn after_last_rule(lines: &[String]) -> String {
    match lines.iter().rposition(|line| is_horizontal_rule(line)) {
        Some(index) => lines[index + 1..].join("\n"),
        None => lines.join("\n"),
    }
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.chars().count() >= 3
        && trimmed
            .chars()
            .all(|ch| matches!(ch, '\u{2500}' | '\u{2501}' | '\u{2550}' | '-' | '\u{2014}'))
}

/// Lines between the composer box's top border (the second horizontal rule
/// from the bottom) and the next rule. Mirrors Herdr's `prompt_box_body`
/// region so option lists in dialogs are not read as the idle prompt.
fn prompt_box_body(lines: &[String]) -> String {
    let mut border_count = 0;
    let mut top = None;
    for (index, line) in lines.iter().enumerate().rev() {
        if is_horizontal_rule(line) {
            border_count += 1;
            if border_count == 2 {
                top = Some(index);
                break;
            }
        }
    }
    let Some(top) = top else {
        return String::new();
    };
    let end = lines[top + 1..]
        .iter()
        .position(|line| is_horizontal_rule(line))
        .map(|relative| top + 1 + relative)
        .unwrap_or(lines.len());
    lines[top + 1..end].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        std::env::current_dir()
            .unwrap()
            .join("target")
            .join("cob-agent-manifest-tests")
            .join(format!("{name}-{}", std::process::id()))
    }

    fn manifest(id: &str, manifest_id: &str, applies: &str, rule_id: &str) -> String {
        format!(
            r#"
schema_version = 1
id = "{id}"
manifest_id = "{manifest_id}"
version = 2
min_engine_version = 1
{applies}

[[rules]]
id = "{rule_id}"
state = "blocked"
priority = 5000
region = "whole"
visible_blocker = true
contains = ["marker"]
"#
        )
    }

    #[test]
    fn all_builtin_manifests_parse_and_compile() {
        for content in BUILTIN_MANIFESTS {
            parse_profile(content, ManifestSource::Builtin).expect("valid builtin manifest");
        }
        let mut registry = Registry::new(None);
        for agent in ["claude", "codex", "gemini", "opencode", "cursor", "amp"] {
            assert!(registry.select_profile(agent, None).is_some(), "{agent}");
        }
    }

    #[test]
    fn exact_and_range_manifests_are_selected_for_client_versions() {
        let dir = test_dir("version-select");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("20.toml"),
            manifest("codex", "codex-20", "agent_versions = [\"2.0.1\"]", "exact"),
        )
        .unwrap();
        fs::write(
            dir.join("21.toml"),
            manifest(
                "codex",
                "codex-21",
                "applies_to = \">=2.1.0,<2.2.0\"",
                "range",
            ),
        )
        .unwrap();
        fs::write(
            dir.join("22.toml"),
            manifest(
                "codex",
                "codex-22",
                "applies_to = \">=2.2.0,<3.0.0\"",
                "newer",
            ),
        )
        .unwrap();

        let mut registry = Registry::new(Some(dir.clone()));
        registry.refresh_if_due();
        let exact = registry
            .select_profile("codex", Some("2.0.1"))
            .expect("exact match");
        assert_eq!(exact.manifest_id, "codex-20");
        let range = registry
            .select_profile("codex", Some("2.1.316"))
            .expect("range match");
        assert_eq!(range.manifest_id, "codex-21");
        let older = registry
            .select_profile("codex", Some("1.9.0"))
            .expect("builtin generic fallback");
        assert_eq!(generic_manifest(&older), "codex");
        let ManifestResolution::Selected(info) = registry.resolve("codex", Some("1.9.0")) else {
            panic!("generic fallback should be selected");
        };
        assert_eq!(info.match_kind, ManifestMatchKind::Generic);
        assert!(
            info.warning
                .as_deref()
                .is_some_and(|warning| warning.contains("generic manifest"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn equally_specific_manifests_are_reported_as_a_conflict() {
        let dir = test_dir("conflict");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("one.toml"),
            manifest(
                "custom",
                "custom-one",
                "applies_to = \">=1.0.0,<2.0.0\"",
                "one",
            ),
        )
        .unwrap();
        fs::write(
            dir.join("two.toml"),
            manifest(
                "custom",
                "custom-two",
                "applies_to = \">=1.0.0,<2.0.0\"",
                "two",
            ),
        )
        .unwrap();

        let mut registry = Registry::new(Some(dir.clone()));
        registry.refresh_if_due();
        assert!(matches!(
            registry.resolve("custom", Some("1.5.0")),
            ManifestResolution::Unavailable {
                issue: ManifestIssue::ConflictingManifests { .. },
                ..
            }
        ));
        let _ = fs::remove_dir_all(dir);
    }

    fn generic_manifest(profile: &Profile) -> String {
        if profile.applies.is_constrained() {
            profile.manifest_id.clone()
        } else {
            profile.agent_id.clone()
        }
    }

    #[test]
    fn version_specific_only_manifests_do_not_apply_without_a_client_version() {
        let dir = test_dir("unknown-version");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("claude-2.toml"),
            manifest(
                "claude",
                "claude-2",
                "applies_to = \">=2.0.0,<3.0.0\"",
                "versioned",
            ),
        )
        .unwrap();

        let mut registry = Registry::new(Some(dir.clone()));
        registry.refresh_if_due();
        let selected = registry
            .select_profile("claude", None)
            .expect("generic builtin remains available");
        assert_eq!(generic_manifest(&selected), "claude");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_custom_agent_with_only_versioned_manifests_is_unavailable_when_version_is_unknown() {
        let dir = test_dir("custom-unknown");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("agent.toml"),
            manifest(
                "custom",
                "custom-1",
                "agent_versions = [\"1.2.3\"]",
                "versioned",
            ),
        )
        .unwrap();

        let mut registry = Registry::new(Some(dir.clone()));
        registry.refresh_if_due();
        assert!(registry.select_profile("custom", None).is_none());
        assert!(matches!(
            registry.resolve("custom", None),
            ManifestResolution::Unavailable {
                issue: ManifestIssue::ClientVersionUnknown { .. },
                ..
            }
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_reload_switches_between_multiple_manifests() {
        let dir = test_dir("multi-reload");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("codex-2.toml");
        fs::write(
            &path,
            manifest(
                "codex",
                "codex-2",
                "applies_to = \">=2.0.0,<3.0.0\"",
                "first",
            ),
        )
        .unwrap();

        let mut registry = Registry::new(Some(dir.clone()));
        registry.refresh_if_due();
        assert_eq!(
            registry
                .select_profile("codex", Some("2.1.0"))
                .unwrap()
                .manifest_id,
            "codex-2"
        );

        fs::write(
            &path,
            manifest(
                "codex",
                "codex-2",
                "applies_to = \">=2.2.0,<3.0.0\"",
                "second",
            ),
        )
        .unwrap();
        registry.last_scan = None;
        registry.refresh_if_due();
        assert_eq!(
            registry
                .select_profile("codex", Some("2.2.0"))
                .unwrap()
                .manifest_id,
            "codex-2"
        );
        assert_eq!(
            registry
                .select_profile("codex", Some("2.1.0"))
                .unwrap()
                .manifest_id,
            "codex"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_override_falls_back_to_builtin_and_reports_warning() {
        let dir = test_dir("invalid");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("codex.toml"), "not = [valid").unwrap();

        let mut registry = Registry::new(Some(dir.clone()));
        registry.refresh_if_due();
        let ManifestResolution::Selected(info) = registry.resolve("codex", None) else {
            panic!("builtin fallback was not selected");
        };
        assert_eq!(info.source, ManifestSource::Builtin);
        assert!(
            info.warning
                .as_deref()
                .is_some_and(|warning| warning.contains("ignored override codex.toml"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn removing_override_restores_builtin_manifest() {
        let dir = test_dir("remove");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("codex.toml");
        fs::write(
            &path,
            r#"
schema_version = 1
id = "codex"
version = 2
min_engine_version = 1

[[rules]]
id = "override_idle"
state = "idle"
priority = 5000
region = "title"
contains = ["override"]
"#,
        )
        .unwrap();

        let mut registry = Registry::new(Some(dir.clone()));
        registry.refresh_if_due();
        let ManifestResolution::Selected(info) = registry.resolve("codex", None) else {
            panic!("override was not selected");
        };
        assert_eq!(info.source, ManifestSource::Override(path.clone()));
        assert_eq!(info.version, 2);

        fs::remove_file(path).unwrap();
        registry.last_scan = None;
        registry.refresh_if_due();
        let ManifestResolution::Selected(info) = registry.resolve("codex", None) else {
            panic!("builtin was not restored");
        };
        assert_eq!(info.source, ManifestSource::Builtin);
        assert_ne!(info.version, 2);
        let _ = fs::remove_dir_all(dir);
    }
}
