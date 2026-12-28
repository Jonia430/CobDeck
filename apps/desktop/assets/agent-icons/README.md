# LobeHub agent icons

The SVGs in this directory come from
[`@lobehub/icons-static-svg`](https://www.npmjs.com/package/@lobehub/icons-static-svg)
1.107.0, which publishes the static assets for
[`@lobehub/icons`](https://www.npmjs.com/package/@lobehub/icons) 6.21.0.

CobDeck embeds the monochrome variants through `ui::agent_icon` for Agent
settings and session rows. GPUI uses each SVG as an alpha mask. The shared
`lobot.svg` uses the upstream foreground paths with an even-odd fill so its
eyes remain visible without the original white backdrop. All marks use
`currentColor` to match the row. The upstream project and its license are at
<https://github.com/lobehub/lobe-icons>.

Filename mapping:

| CobDeck agent id | LobeHub asset |
| --- | --- |
| `claude` | `claudecode.svg` |
| `codex` | `codex.svg` |
| `copilot` | `githubcopilot.svg` |
| `cursor` | `cursor.svg` |
| `opencode`, `opencode2` | `opencode.svg` |
| `pi` | `pi.svg` |
| `devin` | `devin.svg` |
| `kimi` | `kimi.svg` |
| `kilo` | `kilocode.svg` |
| `hermes` | `hermesagent.svg` |
| `qoder`, `qoder-cn` | `qoder.svg` |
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
| `goose` | `goose.svg` |
| `codebuddy` | `codebuddy.svg` |
| `dsh` | `deepseek.svg` |
| `mistral-vibe` | `mistral.svg` |
| `minimax` | `minimax.svg` |
| `mimo` | `xiaomimimo.svg` |
| `openclaw` | `openclaw.svg` |
| `trae` | `trae.svg` |
| `omp`, `prime-agent`, `ante`, `aider`, `crush`, `auggie`, `autohand`, `codebuff`, `freebuff`, `reasonix`, `zcode`, `continue`, `droid`, `rovo`, `openclaude`, `jcode` | `lobot.svg` (shared bot) |

Custom agents use the neutral `IconName::Bot` fallback. Every built-in agent
must have a mapped LobeHub icon.
