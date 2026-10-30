# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

CobDeck is a single native Rust process: a GPU-rendered terminal workspace built on GPUI 0.2.2, with local PTYs (`portable-pty`), SSH (`russh`), tabs/splits, a file tree, an editor, Git, search and agent status. There is no Node, browser or WebView runtime in the app.

The old Web-first prototype is **not in the worktree**; it lives in Git at tag `archive/web-first-2026-10-24` (see `docs/legacy-web.md`). Do not look for `src/`, `server/` or `TerminalPane.tsx` here.

## Commands

Build/run on Windows with Rust GNU (the primary development path):

```powershell
powershell -ExecutionPolicy Bypass -File ./scripts/build.ps1          # debug build
powershell -ExecutionPolicy Bypass -File ./scripts/build.ps1 -Release # release build
powershell -ExecutionPolicy Bypass -File ./scripts/run.ps1            # build + launch
```

The scripts set up MinGW (`PATH`, `CC`, `DLLTOOL`), redirect `TEMP` into `target\tmp`, and copy `libktmw32.a` into the GNU sysroot. Plain `cargo run` on Windows GNU will fail without that environment. With the MSVC toolchain, or on Linux/macOS, plain `cargo run -p cobdeck` works.

Logs go to `%LOCALAPPDATA%\cobdeck\cobdeck.log`.

Tests:

```powershell
powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1                 # cargo test --workspace
powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1 -Package cob-term
cargo test -p cob-term                                                      # pure crate, no Windows env needed
cargo test -p cob-term reflow_keeps_content_exactly_once                     # single test
cargo test -p cob-ssh --test ssh_e2e                                        # in-process SSH server
cargo test -p cob-remote --test sftp_e2e                                    # SFTP against that server
cargo test --workspace
```

Formatting/linting: `cargo fmt --all`, `cargo clippy --workspace --all-targets`. On Windows GNU, clippy needs the MinGW environment that `scripts/build.ps1` exports.

There is no CI configuration; the acceptance baseline is a green `cargo test --workspace`.

## Architecture

### Layering

```text
apps/desktop (bin: cobdeck)
  GPUI window, all app state, rendering, key routing
        │  immutable Frame + input/resize/scroll commands
        ▼
crates/cob-session
  one actor thread per session; owns the only Terminal
        ├── portable-pty          local shell
        └── cob-ssh StreamPeer    SSH shell
        ▼
crates/cob-term
  pure VT/grid/scrollback/frame snapshot + key/mouse encoding
```

`cob-term` must not depend on GPUI, PTY or SSH. `cob-session` must not depend on GPUI. `cob-ssh` must not know about windows. Most other crates are pure, testable domain logic: `cob-layout` (tabs/recursive splits), `cob-workspace` (workspace list + `state.json`), `cob-fs` (workspace-scoped files), `cob-git`, `cob-scm` (SCM sections/resources/view model), `cob-explorer` (lazy file-tree model), `cob-search`, `cob-remote` (SFTP FS), `cob-config`, `cob-connections`, `cob-secret`, `cob-agent`, `cob-brand`.

When adding a feature, put testable logic in the relevant crate and keep `apps/desktop/src/app.rs` for wiring. `app.rs` is now a ~4k-line shell (state types, `new()`, i18n, `Drop`/`EntityInputHandler`/`Render`, tests); feature UI and actions live in child modules under `apps/desktop/src/app/` (`files.rs`, `scm.rs`, `search.rs`, `editor.rs`, `settings.rs`, `ssh.rs`, `workspaces.rs`, `dock.rs`, `shell.rs`, `modals.rs`, `keys.rs`, `context_menu.rs`, `panes.rs`, `palette.rs`, `connections.rs`). Put UI changes in the module that owns the feature, not in the shell.

### Terminal correctness contract (do not break)

- Exactly one `Terminal` per session, owned by the session actor thread. The UI only consumes immutable `Frame` snapshots and **never parses ANSI, replays bytes or keeps a second grid**.
- Output, input and resize all enter the same ordered queue. A resize first drains already-arrived output (up to 512 KiB), then reflows the grid, then notifies the PTY/SSH, then publishes a frame. See `Command::Resize` in `crates/cob-session/src/actor.rs` and `docs/RESIZE.md`.
- Frames are latest-wins and may be dropped (published at most every 8 ms). Bytes are never dropped, reordered or replayed; when the actor is slow, backpressure reaches the PTY.
- A `Frame` is a complete viewport snapshot with a monotonic `generation`. The renderer in `apps/desktop/src/ui/terminal.rs` paints it directly.
- The reflow/flood regression tests in `crates/cob-term/src/terminal.rs` assert every token appears exactly once across interleaved resizes; keep them passing.

### Desktop state model

- `CobDeckApp` holds the active workspace's `layout: Layout` and `panes: HashMap<pane_id, PaneRuntime>`. Other open workspaces are stashed in `spaces: HashMap<workspace_id, SpaceRuntime>`; switching swaps them.
- A `PaneRuntime` owns the `SessionHandle`, its `TerminalView`, and for SSH panes an `SshControl` plus `RemoteFs`.
- Persistence: `state.json` (workspace list/active id), `layouts.json` (per-workspace tabs, splits, pane config), `settings.json` (language, theme, prompt, font size, widths, shortcuts, agents), `recents.json`, `ssh-sessions.json`. All live under `dirs::config_dir()/cobdeck/`, with fallbacks to the exe directory or cwd when that is not writable.
- The right dock (FILES/GIT), editor, terminal search, command palette and Git actions branch on the **active pane**: local pane → `LocalFs`/`cob-git`; SSH pane → `RemoteFs`/`git -C` through `SshControl::exec`.
- All app input fields use the shared `ui/text_field.rs`; all colors go through `theme.rs`; all user-facing strings go through `CobDeckApp::tr(en, zh)` (or `tr_status`/`tr_command`) so English and Chinese stay in sync.

### SSH

`cob-ssh::connect` verifies `~/.ssh/known_hosts` (unknown hosts require explicit `accept_unknown_host_key`; changed keys are always rejected), authenticates by password or private key, then requests a PTY + shell on one channel. `SshControl` opens independent exec/SFTP channels on the same connection for remote files, Git, search and agent discovery. All channels must be drained: russh's per-channel queue is bounded.

Remote and local should behave the same; when adding a file/editor/Git/search feature, implement both sides or explicitly mark the gap.

## Conventions and gotchas

- **Product identity lives only in `cob-brand`** (`NAME`, `SLUG`, `STATE_DIR_ENV`, `LOG_FILE`, …). Never hardcode "CobDeck"/"cobdeck"; the legacy `hive-deck` slug is migration-only and must never be written.
- Code comments and doc comments are English; UI copy is bilingual via `tr`; README and `docs/` are Chinese. Keep that split.
- Filesystem APIs accept only workspace-relative paths; containment is checked with canonicalized paths, not string prefixes. Git uses argv (never a shell), pathspecs over stdin and strict revision/branch validation. Secrets (SSH password/key passphrase) are stored as `cob-secret` ciphertext (DPAPI on Windows only) and must never be logged or echoed.
- Windows DPI: the app enables PerMonitorV2 and uses **logical pixels**; do not divide layout sizes by `scale_factor()`. The titlebar logo is deliberately a PNG because GPUI 0.2.2's embedded-SVG path renders the accent color wrong.
- `profile.release` keeps `debug-assertions = true` on purpose so GPUI compiles shaders at runtime without the Windows SDK's `fxc.exe`. Leave it unless you are also changing the build requirements.
- `apps/desktop/build.rs` embeds the Windows icon from `resources/cobdeck.rc` at resource id 1 (GPUI loads that id).
- `.cargo/config.toml` links the Windows GNU target with `rust-lld`; `rust-toolchain.toml` pins stable, workspace edition is 2024 and MSRV 1.90.
- The root `package.json` only installs `bmad-method` (documentation/process tooling). `npm` is not part of building or running CobDeck.
- Git history uses conventional-ish subjects (`feat:`, `refactor!:`), sometimes with Chinese bodies.

## Where to read more

- `README.md` — user-facing feature list, build prerequisites, known limitations (Chinese, very detailed).
- `docs/PRD.md` — the original product requirements (copied verbatim).
- `docs/PRODUCT.md` — confirmed product intent, the native+SSH architecture decision, PRD mapping and the guardrails future refactors must preserve.
- `docs/ARCHITECTURE.md` — crate boundaries, session data flow, resize ordering, SSH, thread model.
- `docs/RESIZE.md` — why the single-actor design replaced snapshot replay, with the regression-test evidence.
- `docs/MIGRATION.md` — Web→native capability map and the invariants inherited from the old implementation (layout, session metadata, agent heuristics, file/Git safety rules).
- `docs/VSCODE-PARITY.md` — Explorer / editor / search / SCM alignment design, phase plan and REA evidence.
- `docs/VSCODE-PARITY-TODO.md` — remaining Explorer / SCM / search / editor work, prioritized.
- VS Code parity is a means, not the product goal: when a parity refactor would change the agent-centric remote workflow in `docs/PRODUCT.md`, stop and preserve the product intent.
