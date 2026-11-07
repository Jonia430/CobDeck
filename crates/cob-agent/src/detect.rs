//! Screen-manifest agent detection.
//!
//! Modeled on how Herdr detects agent state: a per-agent set of ordered rules
//! is matched against the live bottom of the pane. The session actor feeds a
//! [`Screen`] snapshot; this module is pure and has no terminal or UI
//! dependency.
//!
//! The manifest is intentionally conservative about `blocked`: a rule may
//! only fire on a known approval/question UI, never on generic prose or a
//! question mark in ordinary output. Integration reports (OSC 7501) remain
//! authoritative and are handled by [`crate::StatusTracker`] before these
//! rules run.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use regex::Regex;

/// A snapshot of what the user currently sees in a pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Screen {
    pub title: String,
    /// Visible rows, oldest first. Trailing blanks are already trimmed.
    pub lines: Vec<String>,
}

/// Semantic state produced by a manifest rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenState {
    Working,
    Blocked,
    Idle,
    /// The matched rule is a known overlay; keep the previous state.
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenDetection {
    pub state: ScreenState,
    /// Stable rule id, useful for tests and diagnostics.
    pub rule: &'static str,
    /// The rule matched live idle chrome (an actual prompt box).
    pub visible_idle: bool,
    /// The rule matched a live approval/question UI.
    pub visible_blocker: bool,
    /// The rule matched live working chrome.
    pub visible_working: bool,
}

#[derive(Clone, Copy, Debug)]
enum Region {
    /// The whole visible screen.
    Whole,
    /// The window title (OSC 0/1/2).
    Title,
    /// The last N non-empty lines.
    Bottom(usize),
    /// The first N non-empty lines.
    Top(usize),
    /// Lines after the last horizontal rule (for dialogs framed by `────`).
    AfterLastRule,
}

#[derive(Clone, Copy, Debug)]
enum Test {
    /// Case-insensitive substring; all tests in a rule must pass.
    Contains(&'static str),
    /// A multi-line regex over the region text.
    Regex(&'static str),
    /// Any single line in the region matches.
    LineRegex(&'static str),
    Any(&'static [Test]),
    All(&'static [Test]),
    Not(&'static [Test]),
}

/// Which `visible_*` evidence a rule carries. These flags let the tracker
/// distinguish a live prompt/dialog from a fallback guess.
#[derive(Clone, Copy, Debug, Default)]
struct Visible {
    idle: bool,
    blocker: bool,
    working: bool,
}

const VISIBLE_IDLE: Visible = Visible {
    idle: true,
    blocker: false,
    working: false,
};
const VISIBLE_BLOCKER: Visible = Visible {
    idle: false,
    blocker: true,
    working: false,
};
const VISIBLE_WORKING: Visible = Visible {
    idle: false,
    blocker: false,
    working: true,
};
const NOT_VISIBLE: Visible = Visible {
    idle: false,
    blocker: false,
    working: false,
};

#[derive(Clone, Copy, Debug)]
struct Rule {
    id: &'static str,
    state: ScreenState,
    /// Higher priority wins when several rules match.
    priority: u16,
    region: Region,
    visible: Visible,
    tests: &'static [Test],
}

#[derive(Clone, Copy, Debug)]
struct Profile {
    rules: &'static [Rule],
}

const fn rule(
    id: &'static str,
    state: ScreenState,
    priority: u16,
    region: Region,
    visible: Visible,
    tests: &'static [Test],
) -> Rule {
    Rule {
        id,
        state,
        priority,
        region,
        visible,
        tests,
    }
}

/// True when this agent has a screen manifest. Agents without one keep the
/// generic output-timing heuristics in [`crate::StatusTracker`].
pub fn has_profile(agent: &str) -> bool {
    profile(agent).is_some()
}

/// Match `screen` against the agent's manifest and return the highest-priority
/// rule. `None` means there is no profile, or the agent is known but no rule
/// matched (the tracker then applies its known-agent fallback).
pub fn detect(agent: &str, screen: &Screen) -> Option<ScreenDetection> {
    let profile = profile(agent)?;
    let mut best: Option<&'static Rule> = None;
    for rule in profile.rules {
        let text = region_text(rule.region, screen);
        if rule.tests.iter().all(|test| test_matches(test, &text))
            && best.is_none_or(|current| rule.priority > current.priority)
        {
            best = Some(rule);
        }
    }
    best.map(|rule| ScreenDetection {
        state: rule.state,
        rule: rule.id,
        visible_idle: rule.visible.idle && rule.state == ScreenState::Idle,
        visible_blocker: rule.visible.blocker && rule.state == ScreenState::Blocked,
        visible_working: rule.visible.working && rule.state == ScreenState::Working,
    })
}

/// Which manifest belongs to a built-in catalog id. Kept by id only; the
/// aliases users and the process detector see are derived from
/// [`builtin_catalog`](crate::builtin_catalog), so renaming or adding an alias
/// in the catalog changes detection without a second table to edit.
fn profile_for_id(id: &str) -> Option<&'static Profile> {
    match id {
        "claude" => Some(&CLAUDE),
        "codex" => Some(&CODEX),
        "gemini" => Some(&GEMINI),
        "opencode" => Some(&OPENCODE),
        "cursor" => Some(&CURSOR),
        "amp" => Some(&AMP),
        _ => None,
    }
}

/// Catalog id and every alias, lowercased, mapped to its manifest.
static PROFILES: LazyLock<HashMap<String, &'static Profile>> = LazyLock::new(|| {
    let mut profiles = HashMap::new();
    for definition in crate::definition::builtin_catalog() {
        let Some(profile) = profile_for_id(&definition.id) else {
            continue;
        };
        profiles.insert(definition.id.to_ascii_lowercase(), profile);
        for alias in &definition.aliases {
            profiles
                .entry(alias.to_ascii_lowercase())
                .or_insert(profile);
        }
    }
    profiles
});

fn profile(agent: &str) -> Option<&'static Profile> {
    PROFILES.get(&agent.to_ascii_lowercase()).copied()
}

fn region_text(region: Region, screen: &Screen) -> String {
    match region {
        Region::Whole => screen.lines.join("\n"),
        Region::Title => screen.title.clone(),
        Region::Bottom(count) => bottom_non_empty_lines(&screen.lines, count),
        Region::Top(count) => top_non_empty_lines(&screen.lines, count),
        Region::AfterLastRule => after_last_rule(&screen.lines).join("\n"),
    }
}

/// The last `count` non-empty lines, including any blank lines between them,
/// mirroring Herdr's `bottom_non_empty_lines(N)` region.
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

/// From the top through the `count`-th non-empty line, including blanks.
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

fn after_last_rule(lines: &[String]) -> Vec<String> {
    let is_rule = |line: &str| {
        let trimmed = line.trim();
        trimmed.chars().count() >= 3
            && trimmed
                .chars()
                .all(|ch| matches!(ch, '─' | '━' | '═' | '-' | '—'))
    };
    match lines.iter().rposition(|line| is_rule(line)) {
        Some(index) => lines[index + 1..].to_vec(),
        None => lines.to_vec(),
    }
}

fn test_matches(test: &Test, text: &str) -> bool {
    match test {
        Test::Contains(needle) => contains_ci(text, needle),
        Test::Regex(pattern) => matches_regex(pattern, text),
        Test::LineRegex(pattern) => any_line_matches(pattern, text),
        Test::Any(tests) => tests.iter().any(|test| test_matches(test, text)),
        Test::All(tests) => tests.iter().all(|test| test_matches(test, text)),
        Test::Not(tests) => !tests.iter().any(|test| test_matches(test, text)),
    }
}

fn contains_ci(text: &str, needle: &str) -> bool {
    // Herdr lowercases both sides once per gate; `to_lowercase` (not ASCII
    // only) keeps this aligned for non-ASCII UI text too.
    text.to_lowercase().contains(&needle.to_lowercase())
}

fn any_line_matches(pattern: &'static str, text: &str) -> bool {
    let regex = compiled(pattern);
    let mut cache = regex.lock().unwrap();
    let regex = cache
        .entry(pattern)
        .or_insert_with(|| Regex::new(pattern).expect("valid detection regex"));
    text.lines().any(|line| regex.is_match(line))
}

fn matches_regex(pattern: &'static str, text: &str) -> bool {
    let regex = compiled(pattern);
    let mut cache = regex.lock().unwrap();
    let regex = cache
        .entry(pattern)
        .or_insert_with(|| Regex::new(pattern).expect("valid detection regex"));
    regex.is_match(text)
}

fn compiled(_pattern: &'static str) -> &'static Mutex<HashMap<&'static str, Regex>> {
    static CACHE: LazyLock<Mutex<HashMap<&'static str, Regex>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &CACHE
}

// Claude Code -------------------------------------------------------------

static CLAUDE_RULES: &[Rule] = &[
    rule(
        "osc_title_working",
        ScreenState::Working,
        1100,
        Region::Title,
        VISIBLE_WORKING,
        &[Test::Regex(r"^[\x{2800}-\x{28FF}\x{25D0}-\x{25D3}] ")],
    ),
    rule(
        "transcript_viewer",
        ScreenState::Skip,
        1000,
        Region::Whole,
        NOT_VISIBLE,
        &[
            Test::Contains("showing detailed transcript"),
            Test::Any(&[
                Test::Contains("ctrl+o"),
                Test::Contains("ctrl+e"),
                Test::Contains("↑↓ scroll"),
                Test::Contains("? for shortcuts"),
            ]),
        ],
    ),
    rule(
        "dynamic_workflow_prompt",
        ScreenState::Blocked,
        980,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[
            Test::Contains("run a dynamic workflow?"),
            Test::Contains("esc to cancel"),
        ],
    ),
    rule(
        "mcp_elicitation_prompt",
        ScreenState::Blocked,
        980,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[
            Test::Contains("esc to cancel"),
            Test::LineRegex(r#"(?i)^\s*MCP server ["“].+["”] requests your input\s*$"#),
            Test::Any(&[
                Test::LineRegex(r"^\s*❯?\s*Accept\b"),
                Test::LineRegex(r"^\s*❯?\s*Decline\b"),
            ]),
        ],
    ),
    // First run in a directory: the folder-trust dialog. It also satisfies
    // `blocked_form`, but naming it keeps the diagnostics specific.
    rule(
        "workspace_trust",
        ScreenState::Blocked,
        985,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[
            Test::Regex(r"(?is)quick safety check[^?]{0,200}\?"),
            Test::Contains("yes, i trust this folder"),
            Test::Contains("enter to confirm"),
        ],
    ),
    rule(
        "blocked_form",
        ScreenState::Blocked,
        980,
        Region::AfterLastRule,
        VISIBLE_BLOCKER,
        &[
            Test::Contains("esc to cancel"),
            Test::Any(&[
                Test::Contains("enter to confirm"),
                Test::Contains("enter to select"),
            ]),
        ],
    ),
    // The `/btw` overlay is a side question, not the main turn. Claude Code
    // keeps the idle title while it streams and leaves the overlay open after
    // the answer completes, so its mere presence says nothing about the main
    // session. Treat it as an overlay (Skip) and keep the previous status.
    // The region must be the whole screen: with a long answer the `/btw`
    // prompt scrolls out of the bottom lines while the overlay is still open.
    rule(
        "btw_overlay",
        ScreenState::Skip,
        975,
        Region::Whole,
        NOT_VISIBLE,
        &[
            Test::LineRegex(r"^\s*/btw(?:\s|$)"),
            Test::Contains("esc to close"),
        ],
    ),
    rule(
        "live_turn_working",
        ScreenState::Working,
        970,
        Region::Bottom(12),
        VISIBLE_WORKING,
        &[Test::Contains("esc to interrupt")],
    ),
    rule(
        "background_agents_working",
        ScreenState::Working,
        965,
        Region::Bottom(12),
        VISIBLE_WORKING,
        &[Test::LineRegex(
            r"(?i)^\s*[*·✢✳✶✻✽]\s+waiting for [1-9]\d* background agents? to finish\s*$",
        )],
    ),
    // Claude Code 2.1 words the approval question per tool ("Do you want to
    // create X?", "Do you want to run Y?") instead of the older
    // "Do you want to proceed?". The question can wrap at narrow widths, so
    // match it across lines; numbered Yes/No options plus the Esc hint keep
    // prose out.
    rule(
        "permission_prompt",
        ScreenState::Blocked,
        950,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[
            Test::Regex(r"(?is)do you want to [^?]{0,160}\?"),
            Test::LineRegex(r"(?i)^[\s│┃]*❯?\s*\d\.\s*yes\b"),
            Test::LineRegex(r"(?i)^[\s│┃]*❯?\s*\d\.\s*no\b"),
            Test::Contains("esc to cancel"),
        ],
    ),
    rule(
        "connection_prompt",
        ScreenState::Blocked,
        940,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Contains("do you want to allow this connection?")],
    ),
    rule(
        "waiting_for_permission",
        ScreenState::Blocked,
        930,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Contains("waiting for permission")],
    ),
    rule(
        "amend_hint",
        ScreenState::Blocked,
        920,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Any(&[
            Test::Contains("tab to amend"),
            Test::Contains("ctrl+e to explain"),
        ])],
    ),
    rule(
        "model_picker_menu",
        ScreenState::Skip,
        900,
        Region::Whole,
        NOT_VISIBLE,
        &[
            Test::Contains("select model"),
            Test::Contains("enter to set as default"),
            Test::Contains("esc to cancel"),
            Test::Not(&[Test::Contains("do you want to proceed?")]),
        ],
    ),
    rule(
        "prompt_idle",
        ScreenState::Idle,
        950,
        Region::Bottom(6),
        VISIBLE_IDLE,
        &[
            Test::LineRegex(r"^[\s│┃]*❯"),
            Test::Not(&[
                Test::Contains("esc to cancel"),
                Test::Contains("enter to select"),
                Test::Contains("tab/arrow keys"),
                Test::Contains("arrow keys to navigate"),
                Test::Contains("↑/↓ to navigate"),
            ]),
        ],
    ),
    rule(
        "osc_title_idle",
        ScreenState::Idle,
        250,
        Region::Title,
        VISIBLE_IDLE,
        &[Test::Regex(r"^\x{2733} ")],
    ),
];

static CLAUDE: Profile = Profile {
    rules: CLAUDE_RULES,
};

// Codex -------------------------------------------------------------------

static CODEX_RULES: &[Rule] = &[
    rule(
        "osc_title_blocked",
        ScreenState::Blocked,
        1100,
        Region::Title,
        VISIBLE_BLOCKER,
        &[Test::Contains("Action Required")],
    ),
    rule(
        "osc_title_working",
        ScreenState::Working,
        1050,
        Region::Title,
        VISIBLE_WORKING,
        &[Test::Regex(r"(?:^| )[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏](?: |$)")],
    ),
    rule(
        "transcript_viewer",
        ScreenState::Skip,
        1000,
        Region::Whole,
        NOT_VISIBLE,
        &[
            Test::Contains("↑/↓ to scroll"),
            Test::Contains("pgup/pgdn to"),
            Test::Contains("home/end to jump"),
            Test::Contains("q to quit"),
            Test::Any(&[
                Test::Contains("esc to edit prev"),
                Test::Contains("esc/← to edit prev"),
            ]),
        ],
    ),
    rule(
        "trust_directory",
        ScreenState::Blocked,
        950,
        Region::Top(20),
        VISIBLE_BLOCKER,
        &[Test::Any(&[
            Test::Regex(r"(?is)do\s+you\s+trust\s+the\s+contents\s+of\s+this\s+directory\?"),
            Test::All(&[
                Test::Contains("Trust this folder?"),
                Test::Any(&[
                    Test::Contains("Trust and continue"),
                    Test::Contains("enter continue"),
                ]),
            ]),
        ])],
    ),
    rule(
        "startup_update",
        ScreenState::Blocked,
        950,
        Region::Bottom(20),
        VISIBLE_BLOCKER,
        &[
            Test::Contains("Update available!"),
            Test::Any(&[
                Test::Contains("Update now"),
                Test::Contains("enter continue"),
            ]),
        ],
    ),
    rule(
        "live_strong_blocker",
        ScreenState::Blocked,
        900,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Any(&[
            Test::Contains("press enter to confirm or esc to cancel"),
            Test::Contains("enter to submit answer"),
            Test::Contains("enter to submit all"),
            Test::Contains("allow command?"),
        ])],
    ),
    rule(
        "weak_blocker",
        ScreenState::Blocked,
        600,
        Region::Whole,
        NOT_VISIBLE,
        &[Test::Any(&[
            Test::Contains("[y/n]"),
            Test::Contains("yes (y)"),
            Test::Contains("do you want to"),
            Test::Contains("would you like to"),
        ])],
    ),
    rule(
        "screen_working_fallback",
        ScreenState::Working,
        500,
        Region::Bottom(8),
        VISIBLE_WORKING,
        &[Test::Any(&[
            Test::Contains(" to interrupt)"),
            Test::LineRegex(r"^\s*[^\s›•◦■✗✓─][^\n]* \([0-9hms ]+\)"),
        ])],
    ),
    rule(
        "osc_title_idle",
        ScreenState::Idle,
        100,
        Region::Title,
        VISIBLE_IDLE,
        &[
            Test::Regex(r"\S"),
            Test::Not(&[
                Test::Regex(r"(?:^| )[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏](?: |$)"),
                Test::Contains("Action Required"),
            ]),
        ],
    ),
];

static CODEX: Profile = Profile { rules: CODEX_RULES };

// Gemini ------------------------------------------------------------------

static GEMINI_RULES: &[Rule] = &[
    rule(
        "apply_or_allow_change",
        ScreenState::Blocked,
        300,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Any(&[
            Test::Contains("│ Apply this change"),
            Test::Contains("│ Allow execution"),
            Test::All(&[
                Test::Contains("yes"),
                Test::Any(&[
                    Test::Contains("waiting for user confirmation"),
                    Test::Contains("│ Do you want to proceed"),
                    Test::Contains("do you want to proceed?"),
                ]),
            ]),
            Test::LineRegex(r"(?i)^\s*❯.*(yes|allow)"),
        ])],
    ),
    rule(
        "esc_cancel_working",
        ScreenState::Working,
        100,
        Region::Whole,
        VISIBLE_WORKING,
        &[Test::Contains("esc to cancel")],
    ),
];

static GEMINI: Profile = Profile {
    rules: GEMINI_RULES,
};

// OpenCode ----------------------------------------------------------------

static OPENCODE_RULES: &[Rule] = &[
    rule(
        "permission_required",
        ScreenState::Blocked,
        300,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Any(&[
            Test::Contains("△ Permission required"),
            Test::All(&[
                Test::Contains("esc dismiss"),
                Test::Any(&[
                    Test::Contains("enter confirm"),
                    Test::Contains("enter submit"),
                    Test::Contains("enter toggle"),
                ]),
                Test::Any(&[Test::Contains("↑↓ select"), Test::Contains("⇆ tab")]),
            ]),
        ])],
    ),
    rule(
        "interrupt_hint_working",
        ScreenState::Working,
        110,
        Region::Whole,
        VISIBLE_WORKING,
        &[Test::Any(&[
            Test::Contains("esc to interrupt"),
            Test::Contains("ctrl+c to interrupt"),
            Test::Contains("press esc to interrupt"),
            Test::LineRegex(r"(?i).*opencode.*esc (again to )?interrupt"),
        ])],
    ),
    rule(
        "progress_bar_working",
        ScreenState::Working,
        100,
        Region::Whole,
        VISIBLE_WORKING,
        &[Test::Regex(r"(■|⬝){4,}")],
    ),
];

static OPENCODE: Profile = Profile {
    rules: OPENCODE_RULES,
};

// Cursor Agent ------------------------------------------------------------

static CURSOR_RULES: &[Rule] = &[
    rule(
        "write_file_approval",
        ScreenState::Blocked,
        320,
        Region::Bottom(8),
        VISIBLE_BLOCKER,
        &[
            Test::Contains("write to this file?"),
            Test::Contains("proceed (y)"),
            Test::Any(&[
                Test::Contains("reject & propose changes"),
                Test::Contains("esc or n or p"),
                Test::Contains("add write("),
            ]),
        ],
    ),
    rule(
        "approval_prompt",
        ScreenState::Blocked,
        300,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Any(&[
            Test::All(&[
                Test::Contains("waiting for approval"),
                Test::Contains("run this command?"),
                Test::Any(&[
                    Test::Contains("run (once) (y)"),
                    Test::Contains("skip (esc or n)"),
                ]),
            ]),
            Test::Contains("(y) (enter)"),
            Test::LineRegex(r"(?i)^\s*allow .*\(y\)"),
            Test::Contains("keep (n)"),
            Test::Contains("skip (esc or n)"),
            Test::LineRegex(r"(?i)^\s*(?:→\s*)?run .*\(y\)"),
        ])],
    ),
    rule(
        "stop_hint_working",
        ScreenState::Working,
        100,
        Region::Bottom(6),
        VISIBLE_WORKING,
        &[Test::Contains("ctrl+c to stop")],
    ),
    rule(
        "background_task_status_working",
        ScreenState::Working,
        95,
        Region::Bottom(5),
        VISIBLE_WORKING,
        &[Test::LineRegex(
            r"(?i)\b[1-9][0-9]*\s+background\s+tasks?\b",
        )],
    ),
    rule(
        "spinner_working",
        ScreenState::Working,
        90,
        Region::Bottom(8),
        VISIBLE_WORKING,
        &[Test::LineRegex(
            r"^\s*(⬡|⬢|[\x{2800}-\x{28FF}]+)\s+\p{Alphabetic}+\w*ing\b",
        )],
    ),
];

static CURSOR: Profile = Profile {
    rules: CURSOR_RULES,
};

// Amp ---------------------------------------------------------------------

static AMP_RULES: &[Rule] = &[
    rule(
        "osc_title_plugin_confirmation_blocked",
        ScreenState::Blocked,
        1100,
        Region::Title,
        VISIBLE_BLOCKER,
        &[Test::Contains("Plugin confirmation needed")],
    ),
    rule(
        "osc_title_working",
        ScreenState::Working,
        1050,
        Region::Title,
        VISIBLE_WORKING,
        &[Test::Regex(r"^[\x{2800}-\x{28FF}] ")],
    ),
    rule(
        "approval_footer",
        ScreenState::Blocked,
        300,
        Region::Whole,
        VISIBLE_BLOCKER,
        &[Test::Any(&[
            Test::Contains("waiting for approval"),
            Test::Contains("invoke tool"),
            Test::Contains("run this command?"),
            Test::Contains("allow editing file:"),
            Test::Contains("allow creating file:"),
            Test::Contains("confirm tool call"),
            Test::All(&[
                Test::Contains("approve"),
                Test::Any(&[
                    Test::Contains("allow all for this session"),
                    Test::Contains("allow all for every session"),
                    Test::Contains("allow file for every session"),
                    Test::Contains("deny with feedback"),
                ]),
            ]),
        ])],
    ),
    rule(
        "status_footer_working",
        ScreenState::Working,
        200,
        Region::Bottom(5),
        VISIBLE_WORKING,
        &[Test::LineRegex(
            r"(?i)^\s*╰\s+\S+\s+(thinking|streaming|running tools|waiting)\s+─",
        )],
    ),
    rule(
        "esc_cancel_working",
        ScreenState::Working,
        100,
        Region::Whole,
        VISIBLE_WORKING,
        &[Test::Contains("esc to cancel")],
    ),
    rule(
        "osc_title_idle",
        ScreenState::Idle,
        50,
        Region::Title,
        VISIBLE_IDLE,
        &[
            Test::Contains(" - amp - "),
            Test::Not(&[
                Test::Regex(r"^[\x{2800}-\x{28FF}] "),
                Test::Contains("Plugin confirmation needed"),
            ]),
        ],
    ),
];

static AMP: Profile = Profile { rules: AMP_RULES };

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(title: &str, lines: &[&str]) -> Screen {
        Screen {
            title: title.to_string(),
            lines: lines.iter().map(|line| line.to_string()).collect(),
        }
    }

    fn detect_claude(lines: &[&str]) -> Option<ScreenDetection> {
        detect("claude", &screen("", lines))
    }

    #[test]
    fn claude_blocked_permission_prompt() {
        let detection = detect_claude(&[
            "╭────────────────────────────────╮",
            "│ Do you want to proceed?        │",
            "│ ❯ 1. Yes                       │",
            "│   2. Yes, and don't ask again  │",
            "│   3. No                        │",
            "│ esc to cancel                  │",
            "╰────────────────────────────────╯",
        ])
        .expect("a rule matches");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "permission_prompt");
    }

    /// Captured from Claude Code 2.1.316: the tool-specific approval wording.
    #[test]
    fn claude_blocked_permission_prompt_names_the_tool() {
        let detection = detect_claude(&[
            "  194",
            "  DONE",
            "",
            "❯ Use the Write tool to create a file named cobdeck-approval-test.txt containing hello.",
            "",
            "  Thought for 1s (ctrl+o to expand)",
            "",
            "● Write(cobdeck-approval-test.txt)",
            "",
            "────────────────────────────────────────────────────────────────────────────────────────",
            " Create file",
            " cobdeck-approval-test.txt",
            "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
            "  1 hello",
            "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
            " Do you want to create cobdeck-approval-test.txt?",
            " ❯ 1. Yes",
            "   2. Yes, and switch to accept edits (auto-approve file edits and common file commands) for this",
            "      session (shift+tab)",
            "   3. No",
            "",
            " Esc to cancel · Tab to amend",
        ])
        .expect("a rule matches");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "permission_prompt");
        assert!(detection.visible_blocker);
    }

    /// The question wraps at narrow widths; the rule must still match.
    #[test]
    fn claude_permission_prompt_survives_wrapping() {
        let detection = detect_claude(&[
            " Do you want to create",
            " cobdeck-approval-test.txt?",
            " ❯ 1. Yes",
            "   2. Yes, and switch to accept edits",
            "   3. No",
            " Esc to cancel · Tab to amend",
        ])
        .expect("a rule matches");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "permission_prompt");
    }

    /// Captured from Claude Code 2.1.316 on first launch in a directory.
    #[test]
    fn claude_workspace_trust_prompt() {
        let detection = detect_claude(&[
            "",
            "────────────────────────────────────────────────────────────────────────────────────────",
            " Accessing workspace:",
            "",
            " C:\\Users\\user",
            "",
            " Quick safety check: Is this a project you created or one you trust? (Like your own code, a",
            " well-known open source project, or work from your team). If not, take a moment to review what's in",
            " this folder first.",
            "",
            " Claude Code'll be able to read, edit, and execute files here.",
            "",
            " ❯ No, exit",
            "   Yes, I trust this folder",
            "",
            " Enter to confirm · Esc to cancel",
        ])
        .expect("a rule matches");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "workspace_trust");
        assert!(detection.visible_blocker);
    }

    /// Captured from Claude Code 2.1.316: `/btw` keeps the idle title while it
    /// streams and the overlay stays open after the answer. A long answer
    /// scrolls the `/btw` line out of the bottom region, so this also guards
    /// the region change.
    #[test]
    fn claude_btw_overlay_keeps_the_previous_state() {
        let detection = detect_claude(&[
            "● OK",
            "",
            "✻ Crunched for 0s · done 13:49",
            "",
            "❯ /btw count slowly from 1 to 30, one number per line",
            "",
            "  /btw count slowly from 1 to 30, one number per line",
            "",
            "    1",
            "    2",
            "    3",
            "    4",
            "    5",
            "    6",
            "    7",
            "    8",
            "    9",
            "    10",
            "    11",
            "    12",
            "    13",
            "    14",
            "    15",
            "    16",
            "    17",
            "    18",
            "    19",
            "    20",
            "    21",
            "",
            "  ↑/↓ to scroll · c to copy · f to fork · Esc to close",
        ])
        .expect("a rule matches");
        assert_eq!(detection.state, ScreenState::Skip);
        assert_eq!(detection.rule, "btw_overlay");
        assert!(!detection.visible_working);

        // The short-answer variant used to report Working until the overlay
        // was closed, which pinned the badge in the wrong state.
        let short = detect_claude(&[
            "❯ /btw what is 2+2?",
            "",
            "  /btw what is 2+2?",
            "",
            "    4",
            "",
            "  ↑/↓ to scroll · c to copy · f to fork · Esc to close",
        ])
        .expect("a rule matches");
        assert_eq!(short.state, ScreenState::Skip);
    }

    #[test]
    fn claude_blocked_form() {
        let detection = detect_claude(&[
            "Pick an option",
            "❯ A. First",
            "  B. Second",
            "enter to select · esc to cancel",
        ])
        .expect("a rule matches");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "blocked_form");
    }

    #[test]
    fn claude_working_from_title_and_live_turn() {
        let busy = detect("claude", &screen("⠋ Claude Code", &["working..."]))
            .expect("title rule matches");
        assert_eq!(busy.state, ScreenState::Working);
        assert_eq!(busy.rule, "osc_title_working");

        let live =
            detect_claude(&["* Running tests…", "⏵⏵ esc to interrupt"]).expect("live rule matches");
        assert_eq!(live.state, ScreenState::Working);
        assert_eq!(live.rule, "live_turn_working");
    }

    #[test]
    fn claude_idle_prompt() {
        let detection = detect_claude(&[
            "previous answer",
            "╭──────────────────────────╮",
            "│ ❯                        │",
            "╰──────────────────────────╯",
        ])
        .expect("idle rule matches");
        assert_eq!(detection.state, ScreenState::Idle);
        assert_eq!(detection.rule, "prompt_idle");
    }

    #[test]
    fn claude_transcript_viewer_keeps_the_previous_state() {
        let detection = detect_claude(&[
            "showing detailed transcript",
            "ctrl+o to toggle",
            "? for shortcuts",
        ])
        .expect("skip rule matches");
        assert_eq!(detection.state, ScreenState::Skip);
    }

    #[test]
    fn title_working_outranks_a_blocked_dialog() {
        let detection = detect(
            "claude",
            &screen(
                "⠋ Claude Code",
                &[
                    "Do you want to proceed?",
                    "❯ 1. Yes",
                    "  2. No",
                    "esc to cancel",
                ],
            ),
        )
        .expect("title rule matches");
        assert_eq!(detection.state, ScreenState::Working);
        assert_eq!(detection.rule, "osc_title_working");
    }

    #[test]
    fn question_marks_in_prose_do_not_block() {
        assert!(detect_claude(&["Do you want to talk about the design?"]).is_none());
    }

    #[test]
    fn codex_trust_directory_and_working() {
        let trust = detect(
            "codex",
            &screen(
                "",
                &[
                    "Do you trust the contents of this directory?",
                    "Trust and continue",
                ],
            ),
        )
        .expect("trust rule matches");
        assert_eq!(trust.state, ScreenState::Blocked);
        assert_eq!(trust.rule, "trust_directory");

        let working = detect(
            "codex",
            &screen("", &["• Running command (12s • esc to interrupt)"]),
        )
        .expect("working rule matches");
        assert_eq!(working.state, ScreenState::Working);
    }

    #[test]
    fn codex_action_required_title() {
        let detection =
            detect("codex", &screen("Action Required", &["..."])).expect("title rule matches");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "osc_title_blocked");
    }

    #[test]
    fn codex_idle_title_fallback() {
        let detection = detect("codex", &screen("codex", &["› "])).expect("idle rule matches");
        assert_eq!(detection.state, ScreenState::Idle);
        assert_eq!(detection.rule, "osc_title_idle");
    }

    #[test]
    fn every_manifest_regex_compiles() {
        fn check(tests: &[Test]) {
            for test in tests {
                match test {
                    Test::Regex(pattern) | Test::LineRegex(pattern) => {
                        Regex::new(pattern).unwrap_or_else(|error| panic!("{pattern}: {error}"));
                    }
                    Test::Any(nested) | Test::All(nested) | Test::Not(nested) => check(nested),
                    Test::Contains(_) => {}
                }
            }
        }
        for profile in [&CLAUDE, &CODEX, &GEMINI, &OPENCODE, &CURSOR, &AMP] {
            for rule in profile.rules {
                check(rule.tests);
            }
        }
    }

    #[test]
    fn gemini_and_opencode_rules() {
        let gemini =
            detect("gemini", &screen("", &["│ Apply this change"])).expect("gemini blocked rule");
        assert_eq!(gemini.state, ScreenState::Blocked);
        assert_eq!(gemini.rule, "apply_or_allow_change");

        let opencode = detect("opencode", &screen("", &["△ Permission required"]))
            .expect("opencode blocked rule");
        assert_eq!(opencode.state, ScreenState::Blocked);
        assert_eq!(opencode.rule, "permission_required");

        let working = detect("opencode", &screen("", &["working…", "esc to interrupt"]))
            .expect("opencode working rule");
        assert_eq!(working.state, ScreenState::Working);
        assert_eq!(working.rule, "interrupt_hint_working");
    }

    /// Pins individual rules by id, not only by the state they produce. Rule
    /// 30 (OpenCode progress bar) previously had no test at all, so deleting
    /// it or shadowing it with a higher-priority rule stayed green.
    #[test]
    fn manifest_rules_are_asserted_by_id() {
        let cases: &[(&str, &str, &[&str], &str)] = &[
            (
                "opencode",
                "",
                &["■■■■■■──────────"],
                "progress_bar_working",
            ),
            ("opencode", "", &["⬝⬝⬝⬝"], "progress_bar_working"),
            ("amp", "✳ - amp - ", &[], "osc_title_idle"),
            ("amp", "✳ - amp - ", &["some output"], "osc_title_idle"),
        ];
        for (agent, title, lines, expected) in cases {
            let detection = detect(agent, &screen(title, lines))
                .unwrap_or_else(|| panic!("{agent} {title:?} matched no rule"));
            assert_eq!(
                detection.rule, *expected,
                "{agent} {title:?} {lines:?} matched the wrong rule"
            );
        }
    }

    /// The manifest table is keyed by catalog id and aliases, so the two can
    /// not drift apart: an agent shipped in the catalog resolves to its
    /// manifest through every name users can type.
    #[test]
    fn every_manifest_is_reachable_from_the_catalog() {
        for profile in [&CLAUDE, &CODEX, &GEMINI, &OPENCODE, &CURSOR, &AMP] {
            assert!(
                PROFILES.values().any(|value| std::ptr::eq(*value, profile)),
                "a screen manifest has no catalog entry"
            );
        }
        for definition in crate::definition::builtin_catalog() {
            let Some(expected) = profile_for_id(&definition.id) else {
                continue;
            };
            for name in std::iter::once(&definition.id).chain(definition.aliases.iter()) {
                let found =
                    profile(name).unwrap_or_else(|| panic!("catalog name {name} has no manifest"));
                assert!(
                    std::ptr::eq(found, expected),
                    "catalog name {name} resolved to the wrong manifest"
                );
            }
        }
    }

    #[test]
    fn cursor_approval_and_spinner() {
        let blocked = detect(
            "cursor-agent",
            &screen(
                "",
                &[
                    "waiting for approval",
                    "run this command?",
                    "run (once) (y)",
                ],
            ),
        )
        .expect("cursor approval rule");
        assert_eq!(blocked.state, ScreenState::Blocked);

        let working =
            detect("cursor-agent", &screen("", &["⬡ Thinking"])).expect("cursor spinner rule");
        assert_eq!(working.state, ScreenState::Working);
        assert_eq!(working.rule, "spinner_working");
    }

    #[test]
    fn amp_title_rules() {
        let blocked =
            detect("amp", &screen("Plugin confirmation needed", &[])).expect("amp blocked title");
        assert_eq!(blocked.state, ScreenState::Blocked);
        assert_eq!(blocked.rule, "osc_title_plugin_confirmation_blocked");

        let working = detect("amp", &screen("⠋ amp", &[])).expect("amp working title");
        assert_eq!(working.state, ScreenState::Working);
        assert_eq!(working.rule, "osc_title_working");

        let idle = detect("amp", &screen("✳ - amp - ", &[])).expect("amp idle title");
        assert_eq!(idle.state, ScreenState::Idle);
        assert_eq!(idle.rule, "osc_title_idle");
    }

    #[test]
    fn unknown_agents_have_no_manifest() {
        assert!(!has_profile("aider"));
        assert!(detect("aider", &screen("⠋", &["esc to cancel"])).is_none());
        assert!(has_profile("claude-code"));
        assert!(has_profile("codex"));
    }
}
