# LobeHub agent icons

The SVGs in this directory are copied from
[`@lobehub/icons-static-svg`](https://www.npmjs.com/package/@lobehub/icons-static-svg)
1.107.0, which publishes the static assets for
[`@lobehub/icons`](https://www.npmjs.com/package/@lobehub/icons) 6.21.0.

CobDeck embeds the monochrome variants through `ui::agent_icon` for Agent
settings and session rows because the desktop UI is native GPUI rather than
React. The original `currentColor` fill is preserved so the marks follow the
row's text colour. The upstream project and its license are available at
<https://github.com/lobehub/lobe-icons>.

Filename mapping:

| CobDeck agent id | LobeHub asset |
| --- | --- |
| `claude` | `claudecode.svg` |
| `codex` | `codex.svg` |
| `copilot` | `githubcopilot.svg` |
| `cursor` | `cursor.svg` |
| `opencode` | `opencode.svg` |
| `pi` | `pi.svg` |
| `devin` | `devin.svg` |
| `kimi` | `kimi.svg` |
| `kilo` | `kilocode.svg` |
| `hermes` | `hermesagent.svg` |
| `qoder` | `qoder.svg` |
| `qwen` | `qwen.svg` |
| `mastracode` | `mastra.svg` |
| `grok` | `grok.svg` |
| `antigravity` | `antigravity.svg` |
| `amp` | `amp.svg` |
| `kiro` | `kiro.svg` |
| `gemini` | `geminicli.svg` |
| `cline` | `cline.svg` |
| `command-code` | `commandcode.svg` |
| `muse` | `muse.svg` |

Custom agents use the neutral `IconName::Bot` fallback. Every built-in agent
must have a mapped LobeHub icon.
