//! Screen-manifest agent detection.
//!
//! Rules are versioned TOML data. Bundled manifests provide an offline
//! baseline; files in the configured `agent-detection/` directory override
//! them and are hot-reloaded without restarting CobDeck.

mod manifest;

use std::path::PathBuf;

pub use manifest::{
    ManifestInfo, ManifestIssue, ManifestMatchKind, ManifestResolution, ManifestSource,
};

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
    pub rule: String,
    /// The rule matched live idle chrome (an actual prompt box).
    pub visible_idle: bool,
    /// The rule matched a live approval/question UI.
    pub visible_blocker: bool,
    /// The rule matched live working chrome.
    pub visible_working: bool,
}

/// Select the external override directory used by every status tracker.
///
/// Built-in manifests remain available when this directory is absent or a
/// file is invalid. Changes are picked up within
/// [`manifest::MANIFEST_RELOAD_INTERVAL`].
pub fn configure_manifest_dir(path: Option<PathBuf>) {
    manifest::configure(path);
}

/// True when this agent has an active built-in or override manifest.
pub fn has_profile(agent: &str) -> bool {
    manifest::has_profile(agent, None)
}

/// True when an applicable manifest exists for the running client version.
pub fn has_profile_for_version(agent: &str, client_version: Option<&str>) -> bool {
    manifest::has_profile(agent, client_version)
}

/// Match `screen` against the agent's active manifest.
pub fn detect(agent: &str, screen: &Screen) -> Option<ScreenDetection> {
    manifest::detect(agent, None, screen)
}

/// Match `screen` using only rules applicable to the client version.
pub fn detect_for_version(
    agent: &str,
    client_version: Option<&str>,
    screen: &Screen,
) -> Option<ScreenDetection> {
    manifest::detect(agent, client_version, screen)
}

/// Manifest source, version and non-fatal override warning for diagnostics.
pub fn manifest_info(agent: &str) -> Option<ManifestInfo> {
    match manifest::resolve(agent, None) {
        ManifestResolution::Selected(info) => Some(info),
        ManifestResolution::Unavailable { .. } | ManifestResolution::NotConfigured => None,
    }
}

/// Resolve the selected manifest, or explain why no manifest is applicable.
pub fn resolve_manifest(agent: &str, client_version: Option<&str>) -> ManifestResolution {
    manifest::resolve(agent, client_version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(title: &str, lines: &[&str]) -> Screen {
        Screen {
            title: title.to_string(),
            lines: lines.iter().map(|line| line.to_string()).collect(),
        }
    }

    #[test]
    fn claude_permission_prompt_blocks() {
        let detection = detect(
            "claude",
            &screen(
                "",
                &[
                    "Do you want to create cobdeck-approval-test.txt?",
                    "\u{276f} 1. Yes",
                    "  2. Yes, and switch to accept edits",
                    "  3. No",
                    "Esc to cancel · Tab to amend",
                ],
            ),
        )
        .expect("permission rule");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "permission_prompt");
        assert!(detection.visible_blocker);
    }

    #[test]
    fn claude_prompt_is_idle() {
        let detection = detect(
            "claude",
            &screen(
                "",
                &[
                    "previous answer",
                    "────────────────────────────────",
                    "\u{276f} ",
                    "────────────────────────────────",
                    "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle)",
                ],
            ),
        )
        .expect("idle prompt");
        assert_eq!(detection.state, ScreenState::Idle);
        assert_eq!(detection.rule, "prompt_idle");
        assert!(detection.visible_idle);
    }

    #[test]
    fn claude_working_title_has_priority() {
        let busy =
            detect("claude", &screen("\u{25d0} Claude Code", &["working..."])).expect("title rule");
        assert_eq!(busy.state, ScreenState::Working);
        assert_eq!(busy.rule, "osc_title_working");

        let dialog = detect(
            "claude",
            &screen(
                "\u{280b} Claude Code",
                &[
                    "Do you want to proceed?",
                    "\u{276f} 1. Yes",
                    "  2. No",
                    "esc to cancel",
                ],
            ),
        )
        .expect("title rule");
        assert_eq!(dialog.state, ScreenState::Working);
        assert_eq!(dialog.rule, "osc_title_working");
    }

    #[test]
    fn claude_workspace_trust_and_overlay_rules() {
        let trust = detect(
            "claude",
            &screen(
                "",
                &[
                    "Quick safety check: Is this a project you created or one you trust?",
                    "Yes, I trust this folder",
                    "Enter to confirm",
                ],
            ),
        )
        .expect("trust dialog");
        assert_eq!(trust.rule, "workspace_trust");
        assert_eq!(trust.state, ScreenState::Blocked);

        let btw = detect(
            "claude",
            &screen(
                "",
                &[
                    "\u{276f} /btw explain this",
                    "  /btw explain this",
                    "  answer",
                    "  \u{2191}/\u{2193} to scroll \u{00b7} Esc to close",
                ],
            ),
        )
        .expect("btw overlay");
        assert_eq!(btw.rule, "btw_overlay");
        assert_eq!(btw.state, ScreenState::Skip);

        let transcript = detect(
            "claude",
            &screen(
                "",
                &[
                    "showing detailed transcript",
                    "ctrl+o to toggle",
                    "? for shortcuts",
                ],
            ),
        )
        .expect("transcript overlay");
        assert_eq!(transcript.rule, "transcript_viewer");
        assert_eq!(transcript.state, ScreenState::Skip);
    }

    #[test]
    fn claude_ask_user_question_blocks() {
        let detection = detect(
            "claude",
            &screen(
                "\u{2733} Fruit preference AskUserQuestion",
                &[
                    "  Ask \u{b7} Fruit",
                    "",
                    "  Which fruit do you prefer?",
                    "  \u{276f} 1. Apple",
                    "       Crisp pome fruit, red or green.",
                    "    2. Banana",
                    "       Sweet tropical fruit in a peel.",
                    "    3. Type something else",
                    "",
                    "  \u{2191}/\u{2193} to navigate \u{b7} enter to select \u{b7} esc to cancel",
                ],
            ),
        )
        .expect("ask dialog");
        assert_eq!(detection.state, ScreenState::Blocked);
        assert_eq!(detection.rule, "blocked_form");
        assert!(detection.visible_blocker);
    }

    #[test]
    fn claude_ask_user_question_variants_block() {
        let other = detect(
            "claude",
            &screen(
                "\u{2733} AskUserQuestion fruit preference",
                &[
                    "  Ask \u{b7} Fruit",
                    "",
                    "  Which fruit do you prefer?",
                    "    1. Apple",
                    "    2. Banana",
                    "  \u{276f} 3. Cherry",
                    "",
                    "  \u{2191}/\u{2193} to navigate \u{b7} enter to submit \u{b7} ctrl+g to edit in Notepad \u{b7} esc to cancel",
                ],
            ),
        )
        .expect("free-text answer");
        assert_eq!(other.state, ScreenState::Blocked);
        assert_eq!(other.rule, "blocked_form");

        let multi = detect(
            "claude",
            &screen(
                "\u{2733} AskUserQuestion fruit preference prompt",
                &[
                    "  Ask \u{b7} Fruits",
                    "",
                    "  Which fruits do you like?",
                    "  \u{276f} 1. [ ] Apple",
                    "    2. [ ] Banana",
                    "    3. [ ] Type something else",
                    "       Submit",
                    "",
                    "  \u{2191}/\u{2193} to navigate \u{b7} space to toggle \u{b7} esc to cancel",
                ],
            ),
        )
        .expect("multi-select question");
        assert_eq!(multi.state, ScreenState::Blocked);
        assert_eq!(multi.rule, "blocked_form");
    }

    #[test]
    fn prose_question_does_not_block() {
        assert!(
            detect(
                "claude",
                &screen("", &["Do you want to talk about the design?"])
            )
            .is_none()
        );
    }

    #[test]
    fn codex_trust_working_and_idle_rules() {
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
        .expect("trust rule");
        assert_eq!(trust.state, ScreenState::Blocked);
        assert_eq!(trust.rule, "trust_directory");

        let working = detect(
            "codex",
            &screen("", &["• Running command (12s │ esc to interrupt)"]),
        )
        .expect("working rule");
        assert_eq!(working.state, ScreenState::Working);

        let idle = detect("codex", &screen("codex", &["\u{276f}"])).expect("idle title");
        assert_eq!(idle.state, ScreenState::Idle);
        assert_eq!(idle.rule, "osc_title_idle");

        let action =
            detect("codex", &screen("Action Required", &["..."])).expect("action required title");
        assert_eq!(action.state, ScreenState::Blocked);
        assert_eq!(action.rule, "osc_title_blocked");
    }

    #[test]
    fn gemini_opencode_cursor_and_amp_manifests_are_reachable() {
        assert!(has_profile("gemini"));
        assert!(has_profile("opencode"));
        assert!(has_profile("cursor-agent"));
        assert!(has_profile("amp-local"));

        let gemini =
            detect("gemini", &screen("", &["│ Apply this change"])).expect("gemini blocker");
        assert_eq!(gemini.rule, "apply_or_allow_change");

        let opencode =
            detect("opencode", &screen("", &["△ Permission required"])).expect("opencode blocker");
        assert_eq!(opencode.rule, "permission_required");

        let progress = detect("opencode", &screen("", &["■■■■■■──────────", "⬝⬝⬝⬝"]))
            .expect("opencode progress");
        assert_eq!(progress.rule, "progress_bar_working");

        let cursor =
            detect("cursor-agent", &screen("", &["ctrl+c to stop"])).expect("cursor working");
        assert_eq!(cursor.rule, "stop_hint_working");

        let cursor_blocked = detect(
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
        .expect("cursor approval");
        assert_eq!(cursor_blocked.rule, "approval_prompt");

        let amp = detect("amp", &screen("\u{280b} amp", &[])).expect("amp working");
        assert_eq!(amp.rule, "osc_title_working");

        let amp_blocked =
            detect("amp", &screen("Plugin confirmation needed", &[])).expect("amp blocked title");
        assert_eq!(amp_blocked.rule, "osc_title_plugin_confirmation_blocked");

        let amp_idle = detect("amp", &screen("\u{2733} - amp - ", &[])).expect("amp idle title");
        assert_eq!(amp_idle.state, ScreenState::Idle);
        assert_eq!(amp_idle.rule, "osc_title_idle");
    }

    #[test]
    fn builtin_catalog_aliases_resolve_to_manifests() {
        for definition in crate::definition::builtin_catalog() {
            if !matches!(
                definition.id.as_str(),
                "claude" | "codex" | "gemini" | "opencode" | "cursor" | "amp"
            ) {
                continue;
            }
            for name in std::iter::once(&definition.id).chain(definition.aliases.iter()) {
                assert!(
                    has_profile(name),
                    "catalog name {name} has no active screen manifest"
                );
            }
        }
    }

    #[test]
    fn unknown_agents_have_no_profile() {
        assert!(!has_profile("aider"));
        assert!(detect("aider", &screen("", &["esc to cancel"])).is_none());
    }
}
