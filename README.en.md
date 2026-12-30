<div align="center">
  <img src="docs/icon.png" width="96" alt="CobDeck Logo">

  <h1>CobDeck</h1>

  <p><strong>A native terminal workbench built with GPUI, designed for Agent CLIs</strong></p>

  <p><a href="README.md">简体中文</a> · English</p>

  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-2ea44f.svg" alt="License: MIT"></a>
    <img src="https://img.shields.io/badge/Rust-native-ce422b.svg" alt="Rust">
    <img src="https://img.shields.io/badge/GPUI-0.11-6f42c1.svg" alt="GPUI">
    <img src="https://img.shields.io/badge/libghostty--vt-1.0.1-2ea44f.svg" alt="libghostty-vt">
    <img src="https://img.shields.io/badge/SSH%20%2F%20SFTP-native-0969da.svg" alt="SSH / SFTP">
  </p>

  <p>
    <a href="#highlights">Highlights</a> ·
    <a href="#terminal-model">Terminal model</a> ·
    <a href="#tech-stack">Tech stack</a> ·
    <a href="#build-and-run">Build and run</a> ·
    <a href="#usage">Usage</a> ·
    <a href="#documentation">Documentation</a>
  </p>
</div>

Manage multiple workspaces in one window, with Agent status tracking, terminal splits, file and Git management, and an SSH mode for connecting to multiple remote hosts.

Local sessions run over PTY and remote sessions connect directly over SSH. Files, Git, search, the editor, and Agent detection behave the same locally and remotely, with no server-side component to deploy. For product positioning and architecture trade-offs see [docs/PRODUCT.md](docs/PRODUCT.md); for the original requirements document see [docs/PRD.md](docs/PRD.md) (historical).

<p align="center">
  <a href="docs/overview.png">
    <img src="docs/overview.png" width="100%" alt="CobDeck overview">
  </a>
</p>

## Highlights

- **Lightweight and native**: a single Rust process with no Node, Electron, browser, or WebView; GPU-accelerated rendering on the libghostty-vt terminal kernel.
- **Agent chat and terminals** — Click the bot icon on the tab bar to start a chat. The pane header lets you split, open a CLI, or close the pane. Pick a default under Settings → Agent, or let CobDeck use the first installed chat-capable agent on the current host.
- **Stable terminal output** — Each terminal session owns one `Terminal`. The UI renders complete snapshots, and a single queue processes output, input, and resize events in order.
- **Agent status tracking**: identifies Agents by process tree and combines screen manifests with OSC signals to detect working, waiting with confirmation, idle, and error states, shown as status lights. Built-in support for Claude Code, Codex, Gemini CLI, OpenCode, Cursor Agent, Amp, and more, plus custom Agent registration.
- **Multiple workspaces and splits**: tabs, recursive splits, pane zoom and swap, sidebar groups, and drag-and-drop reordering; layouts and sessions restore with each workspace. Drag files from FILES / GIT into a terminal to insert their paths into the shell or Agent input.
- **Multiple SSH connections**: native SSH / SFTP with multi-host windows for several remote Linux hosts at once. Local and remote windows are strictly separated, known_hosts is verified, and credentials are encrypted with DPAPI.
- **File editing and preview** — The editor supports syntax highlighting, autosave, find and replace, and Markdown preview (`Ctrl+Shift+V`).
- **Side-by-side Git diffs** — Open a text file under Changes to edit the working copy on the right. Click a fold to reveal unchanged lines. After saving, use `+` to stage a hunk or `−` to discard it with confirmation. In the staged view, `−` unstages the hunk. The Commit dropdown includes fetch, fast-forward pull, push, stashes, and worktrees.
- **Appearance** — New installations use Tide. Existing installations keep their selected theme. Open Settings → Appearance → Theme to compare the workspace colors of all 14 themes, including the light Sea Salt theme. The interface supports English and Chinese. [View screenshots](design/tide/README.md)

## Terminal model

- One actor thread per session owns the VT state; the UI consumes complete snapshot frames only and never parses ANSI or replays bytes.
- Output and resize share one ordered queue: drain arrived output, reflow, then notify PTY / SSH.
- Frame publication is latest-wins, so intermediate frames may drop, but bytes are never dropped or replayed. See [architecture](docs/ARCHITECTURE.md) and [resize](docs/RESIZE.md).

## Tech stack

| Layer | Implementation |
| --- | --- |
| UI | gpui-kit 1.1 / official gpui 0.3.0 |
| Terminal kernel | libghostty-vt 1.0.1 |
| PTY / SSH | portable-pty 0.9 / russh 0.64 |
| Async | Tokio |

## Build and run

Rust GNU is recommended on Windows:

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-binutils
.\scripts\build.ps1 -Run      # or scripts\dev.ps1
```

Release 0.2.3: `.\scripts\build.ps1 -Release -Package`, output at `target\dist\CobDeck-win64-0.2.3.zip`. See [docs/BUILD.md](docs/BUILD.md) for dependencies and platform requirements.

Tests: `cargo test --workspace`; `scripts/test.ps1` also runs crate boundary checks.

## Usage

`Ctrl+B c` opens a new tab, `Ctrl+B %` / `Ctrl+B "` splits a pane, `Ctrl+Shift+P` opens the command palette, and `Ctrl+,` opens settings. SSH entry points are the workspace `+` menu, the blank-area context menu, and the command palette. See [docs/USAGE.md](docs/USAGE.md) for all features and shortcuts.

Repositories: [GitHub](https://github.com/Jonia430/CobDeck) · [Gitee](https://gitee.com/jonia430/cob-deck). Settings can check for updates from either source and switch between them.

## Known limitations

ProxyJump is not supported; editor selection is basic; remote pane directories come from periodic probing and may lag a few seconds; remote deletion is permanent. See [docs/LIMITATIONS.md](docs/LIMITATIONS.md) for the full list.

## Roadmap

See [docs/VSCODE-PARITY-TODO.md](docs/VSCODE-PARITY-TODO.md), including editor selection, ProxyJump / port forwarding, persistent sessions ([docs/SESSION-SERVER.md](docs/SESSION-SERVER.md)), Linux packages, and auto-update.

## Documentation

| Document | Contents |
| --- | --- |
| [docs/USAGE.md](docs/USAGE.md) | Features, shortcuts, and mouse behavior |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Crate boundaries, data flow, and threading |
| [docs/BUILD.md](docs/BUILD.md) | Dependencies, build, tests, and release |
| [docs/AGENT-STATUS.md](docs/AGENT-STATUS.md) | Agent process attribution and status rules |
| [docs/LIMITATIONS.md](docs/LIMITATIONS.md) | Known limitations |

## License

MIT, see [LICENSE](LICENSE).
