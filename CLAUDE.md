# CLAUDE.md

This file gives coding agents the repository-specific rules they need before changing CobDeck.

## What this is

CobDeck is a native Rust terminal workspace. The production desktop shell is
`apps/desktop` (Cargo package and binary `cobdeck`), built with
`gpui-kit` 1.1 on official `gpui` 0.3.0. The old 0.x shell was removed on
2026-12-13; its final source remains on the `cobdeck-v0.1` branch. Do not add a
second desktop application.

There is no Node, browser, or WebView runtime in the application.

## Commands

Run these from the repository root on Windows:

```powershell
.\scripts\dev.ps1                         # incremental debug build and launch
.\scripts\dev.ps1 -NoBuild                # relaunch the last debug binary
.\scripts\build.ps1                       # debug build
.\scripts\build.ps1 -Release              # release build
.\scripts\build.ps1 -Release -Package     # portable directory and zip
.\scripts\test.ps1                        # workspace tests + layer checks
.\scripts\test.ps1 -Package cobdeck       # one package
```

The scripts prepare MinGW (`PATH`, `CC`, `DLLTOOL`), place temporary files
under `target\tmp`, provide the GPUI shader compiler, and copy the vendored
ConPTY runtime beside the executable. Use them rather than a bare Windows GNU
`cargo run` when the shell environment has not already been prepared.

Never redirect builds, targets, temp files, or state to the `C:` drive (no
`CARGO_TARGET_DIR=C:\...`, no C-drive temp overrides). If `D:` is out of space,
stop and ask the user to clean it instead of switching drives.

The application binary is `target\<profile>\cobdeck.exe`. Packaged builds rename
it to `CobDeck.exe`.

Tests:

```powershell
cargo test -p cobdeck
cargo test -p cob-term-core
cargo test -p cob-session
cargo test -p cob-connections -p cob-secret
cargo test -p cob-ssh --test ssh_e2e
cargo test -p cob-remote --test sftp_e2e
cargo test --workspace
cargo fmt --all -- --check
```

`scripts/check-layers.ps1` enforces the dependency boundaries between kernel,
display, and theme crates.

State and logs live in `.cobdeck` beside the executable unless overridden.
`COBDECK_STATE_DIR` selects the state directory. The application log is
`cobdeck.log`; panics are appended to `panic.log`.

## Architecture

```text
apps/desktop (bin: cobdeck)
  GPUI window, app state, rendering, shortcuts, dialogs
        |
        v
crates/cob-session
  one actor thread per session; owns the only Terminal
        |
        v
crates/cob-term-core
  VT grid, scrollback, immutable Frame snapshots, key/mouse encoding
```

The terminal kernel is libghostty-vt under `cob-term-core`. The vendored
Windows GNU library is the release target. There is one terminal
implementation and no backend feature or fallback kernel.

Important crate ownership:

- `cob-term-gpui`: `TerminalElement`, terminal paint cache, terminal input,
  selection, scrolling, links, and the GPUI `TerminalView`.
- `cob-session`: PTY/SSH session actors, ordered output/resize commands,
  process probing, and immutable frame publication.
- `cob-agent` / `cob-config`: agent detection/status and persisted settings
  types.
- `cob-layout` / `cob-workspace`: tabs, recursive splits, workspaces, and
  sidebar groups.
- `cob-fs` / `cob-fsops` / `cob-remote`: workspace-scoped file access and
  local/SFTP mutations.
- `cob-git` / `cob-gitcmd` / `cob-search`: Git operations, command
  construction, and search.
- `cob-connections` / `cob-secret` / `cob-ssh`: saved SSH sessions, DPAPI
  secrets, and SSH transport (including long-lived exec byte streams for the
  remote server).
- `cob-server-protocol` / `cob-server-client` / `cob-server-bootstrap`: wire
  protocol (workspace/files/git/events RPCs), async protocol client, and remote
  server probing/upload/launch preparation for `cobdeck-server` (including
  opening the stdio stream for a verified install).
- `cob-server-core`: transport-independent server runtime: opened workspaces,
  shared file watcher and event log, workspace-scoped file RPCs (`cob-fs`),
  content/name search (`cob-search`), and Git queries/mutations (`gix` status
  with `cob-git` fallback; repository writes serialized per git directory).
- `apps/server` (bin: `cobdeck-server`): remote workspace server (stdio
  transport, `~/.cobdeck` state layout, single-instance lock, connection
  handshake/heartbeat, topic-filtered event subscriptions and push delivery;
  domain logic lives in `cob-server-core`).
- `cob-brand` / `cob-persist` / `cob-theme`: product identity, atomic JSON
  persistence, and display-only theme data.

Within `apps/desktop`, `src/app.rs` owns the shell and long-lived state.
Feature code lives in focused modules such as `editor.rs`, `diff_pane.rs`,
`tool_panel.rs`, `terminal_pane.rs`, `prefs.rs`, `layout_store.rs`,
`connections.rs`, `remote.rs`, and `ui/`. Put new pure models in their owning
module or crate with unit tests instead of expanding `app.rs` unnecessarily.

## Terminal contract

- Exactly one `Terminal` is owned by each session actor. The UI consumes
  immutable `Frame` snapshots and never parses ANSI, replays bytes, or keeps a
  second terminal grid.
- Output, input, and resize enter the same ordered queue. Frames may be
  dropped and are latest-wins, but bytes must never be dropped, reordered, or
  replayed.
- A new visible `Frame` field must participate in frame-equality checks or
  the screen can become stale.
- Theme changes reach the actor through `cob-term-gpui`; the kernel receives
  only the plain terminal palette. Do not paint cells in the application.
- IME composition must not gate ordinary terminal keys. Backspace, Enter,
  arrows, and other keys that reach `TerminalView` belong to the terminal.
- Keep `cob-term-core` independent of GPUI, PTY, and SSH. Keep `cob-session`
  independent of GPUI. Keep `cob-theme` render-free.

## Application rules

- Run SSH/SFTP asynchronous work on `crate::runtime::runtime()`. GPUI executor
  futures have no Tokio reactor, and a panic there can abort the process.
- Use `gpui_kit::open_window` for application windows so dialog/window state
  plugins are present. A raw `cx.open_window` can make later dialog APIs panic.
- Route every user-facing string through `crate::i18n::{tr, tr_args}` and add
  the English entry to `locales/ui.yml`. The locale coverage test must pass.
- UI copy stays minimal. Do not add a subtitle or helper paragraph that
  repeats a title, label, placeholder, or visible action.
- Use gpui-kit components and the active CobDeck theme. Theme files are JSON
  under `apps/desktop/themes/`; `build.rs` embeds them.
- Preserve UTF-8 BOM, UTF-16 LE/BE, and LF/CRLF/CR when saving files. Writes
  use a sibling temporary file and rename; a failed save must leave the
  original file intact.
- File APIs accept workspace-relative paths unless the API explicitly handles
  remote absolute workspace roots. Validate containment after canonicalizing
  existing ancestors; do not rely on string prefixes.
- Secrets and key passphrases use `cob-secret::Ciphertext` and must never be
  logged. Never commit certificates or private keys.
- Product identity and environment names come from `cob-brand`; do not
  duplicate brand literals.
- Code comments and doc comments are English. `README.md` and `docs/` may be
  Chinese. Keep UI copy localized through the catalog.

## Persistence

The 1.0 shell writes:

- `prefs.json`: appearance, terminal, shortcuts, connections, and agent
  preferences.
- `workspaces.json`: workspace list and active workspace.
- `layouts.json`: per-workspace tabs, splits, active pane, cwd, editor tabs,
  and dock state.
- `last-session.json`: local/remote window restoration.
- `history/local.json` and remote `history/commands.json`: shell suggestions.
- remote workspace files under `remote/<user>@<host>-<port>/`.

`legacy_migration` is a one-way import for old 0.1 state. Keep it isolated from
normal 1.0 reads and writes.

## Verification

For structural changes, run the same checks before and after:

```powershell
cargo fmt --all -- --check
cargo test -p cobdeck
.\scripts\check-layers.ps1
```

For release or packaging changes also run:

```powershell
.\scripts\build.ps1 -Release
.\scripts\build.ps1 -Release -Package
```

Real-window checks require an interactive desktop. Use `scripts/ui.ps1` to
drive Win32 input and capture screenshots, and `scripts/smoke.ps1` for the v1
startup/palette smoke pass. Set `COBDECK_FRAME_BUDGET=1` and
`RUST_LOG=cobdeck=debug` when collecting frame-budget lines.

## Where to read more

- `apps/desktop/README.md`: implemented behavior, structure, and validation
  history.
- `docs/1.0-REFACTOR.md`: migration phases and acceptance criteria.
- `docs/BUILD.md`: toolchain, build, packaging, signing, and platform notes.
- `docs/ARCHITECTURE.md`: crate boundaries and session data flow.
- `docs/GPUI-KIT.md`: component ownership and gpui-kit integration.
- `docs/USAGE.md` / `docs/LIMITATIONS.md`: user behavior and known gaps.
- `docs/AGENT-STATUS.md` / `docs/AGENT-MANIFESTS.md`: agent detection.
- `docs/RESIZE.md`: ordered resize/reflow contract and regression evidence.
