//! LobeHub agent brand marks used by Agent settings and sessions.
//!
//! The upstream package ships React components; CobDeck is a native GPUI app,
//! so it embeds the matching monochrome SVGs from the package's static-svg
//! distribution. Their `currentColor` fills inherit the surrounding row colour
//! instead of forcing a theme-specific brand palette.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    /// The GPUI view is single-threaded, so a thread-local cache can own the
    /// parsed icon handles without imposing `Send + Sync` on GPUI styles.
    static ICONS: RefCell<HashMap<&'static str, Icon>> = RefCell::default();
}

fn canonical_agent_id(agent_id: &str) -> Option<&'static str> {
    match agent_id {
        "claude" | "claude-code" => Some("claude"),
        "codex" => Some("codex"),
        "copilot" | "github-copilot" => Some("copilot"),
        "cursor" | "cursor-agent" => Some("cursor"),
        "opencode" | "open-code" | "opencode2" => Some("opencode"),
        "pi" => Some("pi"),
        "devin" | "devin-cli" => Some("devin"),
        "kimi" | "kimi-code" => Some("kimi"),
        "kilo" | "kilo-code" => Some("kilo"),
        "hermes" | "hermes-agent" => Some("hermes"),
        "qoder" | "qodercli" | "qoder-cn" | "qoderclicn" | "qodercn" => Some("qoder"),
        "qwen" | "qwen-code" => Some("qwen"),
        "mastracode" => Some("mastracode"),
        "grok" | "grok-cli" => Some("grok"),
        "antigravity" | "antigravity-cli" => Some("antigravity"),
        "amp" => Some("amp"),
        "kiro" | "kiro-cli" => Some("kiro"),
        "gemini" | "gemini-cli" => Some("gemini"),
        "cline" => Some("cline"),
        "command-code" => Some("command-code"),
        "muse" | "muse-code" => Some("muse"),
        "goose" => Some("goose"),
        "codebuddy" | "cbc" => Some("codebuddy"),
        "dsh" | "dsh-tui" => Some("deepseek"),
        "mistral-vibe" | "vibe" => Some("mistral"),
        "minimax" | "mcode" | "minimax-code" => Some("minimax"),
        "mimo" => Some("mimo"),
        "openclaw" => Some("openclaw"),
        "trae" | "traecli" => Some("trae"),
        // LobeHub has no dedicated mark for these catalog entries. Keep an
        // explicit list so a new built-in still requires an icon decision.
        "omp" | "prime-agent" | "ante" | "aider" | "crush" | "auggie" | "autohand" | "codebuff"
        | "freebuff" | "reasonix" | "zcode" | "continue" | "droid" | "rovo" | "openclaude"
        | "jcode" => Some("lobot"),
        _ => None,
    }
}

fn lobehub_svg(agent_id: &str) -> &'static [u8] {
    match agent_id {
        "claude" => include_bytes!("../../assets/agent-icons/claudecode.svg"),
        "codex" => include_bytes!("../../assets/agent-icons/codex.svg"),
        "copilot" => include_bytes!("../../assets/agent-icons/githubcopilot.svg"),
        "cursor" => include_bytes!("../../assets/agent-icons/cursor.svg"),
        "opencode" => include_bytes!("../../assets/agent-icons/opencode.svg"),
        "pi" => include_bytes!("../../assets/agent-icons/pi.svg"),
        "devin" => include_bytes!("../../assets/agent-icons/devin.svg"),
        "kimi" => include_bytes!("../../assets/agent-icons/kimi.svg"),
        "kilo" => include_bytes!("../../assets/agent-icons/kilocode.svg"),
        "hermes" => include_bytes!("../../assets/agent-icons/hermesagent.svg"),
        "qoder" => include_bytes!("../../assets/agent-icons/qoder.svg"),
        "qwen" => include_bytes!("../../assets/agent-icons/qwen.svg"),
        "mastracode" => include_bytes!("../../assets/agent-icons/mastra.svg"),
        "grok" => include_bytes!("../../assets/agent-icons/grok.svg"),
        "antigravity" => include_bytes!("../../assets/agent-icons/antigravity.svg"),
        "amp" => include_bytes!("../../assets/agent-icons/amp.svg"),
        "kiro" => include_bytes!("../../assets/agent-icons/kiro.svg"),
        "gemini" => include_bytes!("../../assets/agent-icons/geminicli.svg"),
        "cline" => include_bytes!("../../assets/agent-icons/cline.svg"),
        "command-code" => include_bytes!("../../assets/agent-icons/commandcode.svg"),
        "muse" => include_bytes!("../../assets/agent-icons/muse.svg"),
        "goose" => include_bytes!("../../assets/agent-icons/goose.svg"),
        "codebuddy" => include_bytes!("../../assets/agent-icons/codebuddy.svg"),
        "deepseek" => include_bytes!("../../assets/agent-icons/deepseek.svg"),
        "mistral" => include_bytes!("../../assets/agent-icons/mistral.svg"),
        "minimax" => include_bytes!("../../assets/agent-icons/minimax.svg"),
        "mimo" => include_bytes!("../../assets/agent-icons/xiaomimimo.svg"),
        "openclaw" => include_bytes!("../../assets/agent-icons/openclaw.svg"),
        "trae" => include_bytes!("../../assets/agent-icons/trae.svg"),
        "lobot" => include_bytes!("../../assets/agent-icons/lobot.svg"),
        _ => unreachable!("canonical agent id without an SVG"),
    }
}

fn lobehub_icon(agent_id: &str) -> Option<Icon> {
    let id = canonical_agent_id(agent_id)?;
    ICONS.with(|icons| {
        Some(
            icons
                .borrow_mut()
                .entry(id)
                .or_insert_with(|| Icon::default().data(lobehub_svg(id)))
                .clone(),
        )
    })
}

/// The mapped LobeHub icon for a built-in agent, or a neutral bot for custom agents.
pub(crate) fn agent_icon(agent_id: &str) -> Icon {
    lobehub_icon(agent_id).unwrap_or_else(|| Icon::new(IconName::Bot))
}

/// The brand mark for an Agent session, or the terminal glyph for a shell.
pub(crate) fn session_icon(agent_id: Option<&str>) -> Icon {
    agent_id.map_or_else(|| Icon::new(IconName::SquareTerminal), agent_icon)
}

#[cfg(test)]
mod tests {
    use super::{lobehub_icon, lobehub_svg};

    #[test]
    fn maps_primary_agent_clis_to_lobehub_icons() {
        for id in [
            "claude",
            "codex",
            "copilot",
            "cursor",
            "opencode",
            "gemini",
            "command-code",
            "opencode2",
            "goose",
            "codebuddy",
            "dsh",
            "mistral-vibe",
            "minimax",
            "mimo",
            "qoder-cn",
            "openclaw",
            "trae",
        ] {
            assert!(lobehub_icon(id).is_some());
            let canonical = super::canonical_agent_id(id).unwrap();
            let svg = std::str::from_utf8(lobehub_svg(canonical)).unwrap();
            assert!(svg.starts_with("<svg"), "{id} should embed an SVG");
            assert!(
                svg.contains("currentColor"),
                "{id} should inherit the UI colour"
            );
        }
    }

    #[test]
    fn custom_agents_do_not_claim_a_builtin_brand() {
        assert!(lobehub_icon("my-agent").is_none());
    }

    #[test]
    fn every_builtin_agent_has_a_lobehub_icon() {
        for agent in cob_agent::builtin_catalog() {
            assert!(
                lobehub_icon(&agent.id).is_some(),
                "{} is built in but has no LobeHub icon",
                agent.id
            );
            let canonical = super::canonical_agent_id(&agent.id).unwrap();
            let data = std::str::from_utf8(lobehub_svg(canonical)).unwrap();
            assert!(
                data.contains("currentColor"),
                "{} must follow the theme",
                agent.id
            );
        }
    }
}
