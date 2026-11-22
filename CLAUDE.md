# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

CobDeck is a single native Rust process: a GPU-rendered terminal workspace built on GPUI 0.2.2, with local PTYs (`portable-pty`), SSH (`russh`), tabs/splits, a file tree, an editor, Git, search and agent status. There is no Node, browser or WebView runtime in the app.

Local shells live in local windows; an SSH connection opens a remote window unless a remote window is already in front and `multi_host_window` is on, in which case the host joins that window. A window is either local or remote — local and SSH panes are never mixed in one window. A remote window holds one or more SSH hosts (each with its own workspaces, layouts, history and control connection); see "Multi-host remote windows" below.

The old Web-first prototype is **not in the worktree**; it lives in Git at tag `archive/web-first-2026-10-24` (see `docs/legacy-web.md`). Do not look for `src/`, `server/` or `TerminalPane.tsx` here.

## Commands

Build/run on Windows with Rust GNU (the primary development path):

```powershell
powershell -ExecutionPolicy Bypass -File ./scripts/build.ps1          # debug build
powershell -ExecutionPolicy Bypass -File ./scripts/build.ps1 -Release # release build
powershell -ExecutionPolicy Bypass -File ./scripts/build.ps1 -Release -Sign # release + sign
powershell -ExecutionPolicy Bypass -File ./scripts/run.ps1            # build + launch
powershell -ExecutionPolicy Bypass -File ./scripts/dev.ps1            # incremental cargo run (debug)
powershell -ExecutionPolicy Bypass -File ./scripts/dev.ps1 -NoBuild   # relaunch the last binary
powershell -ExecutionPolicy Bypass -File ./scripts/sign.ps1 -SelfSigned # sign an existing exe
```

The scripts set up MinGW (`PATH`, `CC`, `DLLTOOL`), redirect `TEMP` into `target\tmp`, and copy `libktmw32.a` into the GNU sysroot. Plain `cargo run` on Windows GNU will fail without that environment. With the MSVC toolchain, or on Linux/macOS, plain `cargo run -p cobdeck` works.

The terminal kernel is `libghostty-vt` by default (`vt-ghostty` feature on `cobdeck`). `scripts/build.ps1 -Alacritty` / `scripts/test.ps1 -Alacritty` (or `--no-default-features`) switches back to `alacritty_terminal`; targets without the vendored Windows GNU library (MSVC, Linux, macOS) fall back to alacritty at build time with a warning. On Linux the GPUI X11/Wayland dev libraries are required, the lockfile pins `libc` 0.2.189 (do not `cargo update` it), and small-memory machines need `CARGO_BUILD_JOBS=1 CARGO_PROFILE_DEV_DEBUG=0` or `rustc` gets OOM-killed.

Logs go to `cobdeck.log` in the state directory: a repository build writes `target\debug\.cobdeck\cobdeck.log`, and an install whose program directory is not writable falls back to `%LOCALAPPDATA%\cobdeck\cobdeck.log`.

Tests:

```powershell
powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1                    # cargo test --workspace
powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1 -Package cob-term
powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1 -Alacritty         # test the alacritty_terminal kernel
cargo test -p cob-term                                                         # pure crate, no Windows env needed
cargo test -p cob-term reflow_keeps_content_exactly_once                       # single test (runs in both kernels)
cargo test -p cob-session                                                      # real PTY + agent attribution
cargo test -p cob-connections -p cob-secret                                    # recents/saved SSH sessions, DPAPI
cargo test -p cob-ssh --test ssh_e2e                                           # in-process SSH server
cargo test -p cob-remote --test sftp_e2e                                       # SFTP against that server
cargo test -p cob-ssh --test remote_probe_e2e                                  # opt-in; needs COBDECK_TEST_SSH_* env vars
cargo test -p cobdeck fs_service::remote_e2e -- --ignored                      # opt-in; same env vars, real SFTP + find/grep
cargo test --workspace
```

`scripts/test.ps1` also runs `scripts/check-layers.ps1` after cargo, so the crate-boundary rules are part of the test baseline.

Formatting/linting: `cargo fmt --all`, `cargo clippy --workspace --all-targets`. On Windows GNU, clippy needs the MinGW environment that `scripts/build.ps1` exports.

There is no CI configuration; the acceptance baseline is a green `cargo test --workspace`.

Real-window checks need an interactive desktop: `scripts/smoke.ps1` launches the release binary with an isolated `COBDECK_STATE_DIR` and drives it through `scripts/ui.ps1` (Win32 input + screenshots, `target\smoke\shots`), parsing `frame budget:` lines. Developer env switches: `COBDECK_FORCE_SOFTWARE=1` forces the software-render cadence on any machine, `COBDECK_FRAME_BUDGET=1` + `RUST_LOG=cobdeck=debug` prints frame-budget averages, `COBDECK_FRAME_TRACE=1` logs one line per painted frame, `COBDECK_COMPACT_WINDOW=1` opens a small window for measuring full-redraw cost. `COBDECK_STATE_DIR`, `COBDECK_THEME_DIR`, `COBDECK_AGENT_DETECTION_DIR` override state, themes and agent manifests; `COBDECK_GHOSTTY_LIB_DIR` points a Ghostty build at a locally built library.

## Architecture

### Layering

```text
apps/desktop (bin: cobdeck)
  GPUI windows, all app state, rendering, key routing
        │  immutable Frame + input/resize/scroll commands
        ▼
crates/cob-session
  one actor thread per session; owns the only Terminal
        ├── portable-pty          local shell
        ├── cob-ssh StreamPeer    SSH shell
        └── process probe         local agent attribution
        ▼
crates/cob-term
  pure VT/grid/scrollback/frame snapshot + key/mouse encoding
  (libghostty-vt kernel by default; alacritty_terminal fallback)
```

The two kernels live side by side under `crates/cob-term/src/` (`terminal.rs` for alacritty, `ghostty/` for libghostty-vt), cfg-gated behind the same `Terminal` API. Build-time kernel selection is in `crates/cob-term/build.rs`; both implementations carry the reflow/flood regression tests. The feature can be enabled while the target still falls back, so anything that reports or branches on the kernel must read `cob_term::GHOSTTY_BACKEND`, never `cfg!(feature = "vt-ghostty")`.

`cob-term` must not depend on GPUI, PTY or SSH. `cob-session` must not depend on GPUI. `cob-ssh` must not know about windows. `cob-theme` is display data and must not depend on GPUI; `cob-term` / `cob-session` / `cob-ssh` / `cob-git` must never depend on `cob-theme` (`scripts/check-layers.ps1` enforces both). Most other crates are pure, testable domain logic: `cob-layout` (tabs/recursive splits), `cob-workspace` (workspace list + `state.json`), `cob-fs` (workspace-scoped files), `cob-fsops` (shared local/SFTP mutation + save decisions), `cob-git`, `cob-gitcmd` (local/SSH Git command construction + path/revision validation), `cob-scm` (SCM sections/resources/view model), `cob-explorer` (lazy tree, nesting, globs), `cob-search`, `cob-remote` (SFTP FS), `cob-history` (shell command history + completion menu model), `cob-theme` (built-in palettes as display data; no `gpui`), `cob-config`, `cob-connections`, `cob-secret`, `cob-agent` (catalog, process attribution, screen manifests, status machine), `cob-brand`, `cob-persist` (atomic JSON writes).

When adding a feature, put testable logic in the relevant crate and keep `apps/desktop/src/app.rs` for wiring. `app.rs` is a ~6.3k-line shell (app state, `new()`, i18n, `Drop`/`EntityInputHandler`/`Render`, tests); feature UI and actions live in child modules under `apps/desktop/src/app/` (`files.rs`, `scm.rs`, `search.rs`, `editor/`, `editor_drawer.rs`, `settings.rs`, `ssh.rs`, `remote.rs`, `hosts.rs`, `workspaces.rs`, `dock.rs`, `shell.rs`, `modals.rs`, `keys.rs`, `context_menu.rs`, `panes.rs`, `palette.rs`, `connections.rs`, `image_info.rs`, `ids.rs`, `pane_icons.rs`). The editor's children are `editor/{diff,find,image,nav,scrollbar}.rs`; the editor tab/diff models live in `editor_model.rs`, image geometry in `image_model.rs`, and Alt+Left/Right history in `nav.rs`; keep new models there rather than in the shell. Put UI changes in the module that owns the feature, not in the shell.

### Terminal correctness contract (do not break)

- Exactly one `Terminal` per session, owned by the session actor thread. The UI only consumes immutable `Frame` snapshots and **never parses ANSI, replays bytes or keeps a second grid**.
- Output, input and resize all enter the same ordered queue. Resize commands are coalesced and the newest one is applied on the actor tick (the frame interval: 8 ms on hardware, 33 ms when a software renderer is active), after draining already-arrived output (up to 512 KiB) and reflowing the grid. During a splitter drag, `HoldResize` keeps the grid at its previous size and `HoldPty` keeps the PTY size stable; releasing applies one final reflow, then flushes the PTY/SSH size (150 ms quiet outside a drag), with the width clamped to at least 20 columns. See `Command::Resize`/`Command::HoldResize`/`Command::HoldPty` in `crates/cob-session/src/actor.rs` and docs/RESIZE.md "Split hold / Grid & PTY settled".
- Frames are latest-wins and may be dropped (published at most every 8 ms). A frame whose picture is identical to the last published one is not republished: `Frame::shows_same_picture` compares every field the renderer reads and deliberately ignores `generation` (a cache key). Add any new visible `Frame` field there, or an output that changes it will never reach the screen. Bytes are never dropped, reordered or replayed; the feed queue is **bounded** (`FEED_CAPACITY` = 128 chunks of ≤64 KiB), so when the actor is slow the transport blocks and backpressure reaches the PTY/SSH instead of growing memory. Scroll commands go through the same throttle.
- `SessionHandle` exposes `frames()`, `wake()`, `events()` and `meta()` as accessors; the fields themselves are private so a holder can read the stream but never replace it or take another consumer's events.
- The session title has one authority: `SessionMeta::title`, parsed by `cob-agent::StatusTracker`. Do not add a title copy to `Frame`, `Terminal` or `SessionEvent`; the UI reads it from `SessionHandle::meta()`.
- `SessionEvent::Meta` is only a wake-up. Metadata is stored once in the handle's mutex as an `Arc<SessionMeta>`; readers clone the pointer, never the snapshot. Do not carry a `SessionMeta` snapshot in the event or cache one in `TerminalView`.
- Keyboard ownership is `CobDeckApp::keyboard_owner()` (`app/panes.rs`, `KeyboardOwner`). Every dialog/menu/popup is listed there once; `modal_is_open()` is derived from it.
- A `Frame` is a complete viewport snapshot with a monotonic `generation`. The renderer in `apps/desktop/src/ui/terminal.rs` paints it directly and never holds the `SessionHandle`; `TerminalView` measures the pane at paint time and issues the ordered resize itself. Cell colours are resolved inside `cob-term`, so a theme change must reach the actor: `TerminalView::apply_style(TerminalStyle, cx)` is the only caller of `SessionHandle::set_palette` (`Command::SetPalette`), and it also applies the theme's font, inset and scrollbar width; never repaint cells from the UI. The kernel still only ever receives a `Palette`.
- `Actor::finish` is idempotent and sends `SessionEvent::Exited` exactly once; a normal exit must not be re-finished as killed by the loop tail.
- The reflow/flood regression tests in `crates/cob-term/src/terminal.rs` and `crates/cob-term/src/ghostty/tests.rs` assert every token appears exactly once across interleaved resizes; keep both kernels passing.

### Desktop state model

- `CobDeckApp` holds the active workspace's `layout: Layout` and `panes: HashMap<pane_id, PaneRuntime>`. Other open workspaces are stashed in `spaces: HashMap<workspace_id, SpaceRuntime>`; switching swaps them.
- A `PaneRuntime` owns the `SessionHandle`, its `TerminalView`, and for SSH panes an `SshControl` plus `RemoteFs`. `PaneRuntime.cwd` is the spawn directory; the live local cwd is `SessionHandle::current_dir()` (Windows reads the PEB, Linux reads `/proc/<pid>/cwd`; macOS local returns `None`). New tabs use the workspace root, splits use the live cwd.
- A window is local or remote (`RemoteWindow { user, host, port, home, shell, control, config }`), never both. Local windows restore `layouts.json`; remote windows own their workspace list and layouts under `remote/<user>@<host>-<port>/`. Remote panes are never restored into a local window.
- Persistence lives in one state directory: `<exe dir>/.cobdeck/` when it is writable (the default for a repository build and a portable copy), else `dirs::config_dir()/cobdeck/`, else `./.cobdeck`; `COBDECK_STATE_DIR` overrides. A per-user installation is imported once when the portable directory takes over, and the log / `panic.log` follow the same directory. Files:
  - `state.json` (workspace list/active id), `layouts.json` (per-workspace tabs, splits, pane config), `settings.json` (language, theme, terminal/interface font size, widths, shortcuts, agents, editor auto-save, explorer nesting/badges), `recents.json`, `ssh-sessions.json`, `history/local.json` and `history/<user>@<host>-<port>.json` (shell history for Tab completion, scoped to this machine or one SSH host; merged before each write), and `themes/*.toml` (user themes; `ThemeId` is `file:<stem>`);
  - `workspace-state.json` (open files, active file, cursor positions), `last-session.json` (last active window mode: `local` or `remote{user,host,port}`), `backups/<workspace>.json` (hot-exit dirty buffers for **every** local workspace, written atomically and deleted together with the workspace), and the `remote/<user>@<host>-<port>/` subtree;
  - `known_hosts` at the config dir is the fallback when `~/.ssh/known_hosts` is not writable.
- State file names come only from `apps/desktop/src/storage.rs`; do not `with_file_name`/`join("state.json")` in a feature module.
- `settings.editor_mode` selects `classic` (the layout column) or `drawer` (the root overlay). `editor_drawer_open` is runtime-only and starts closed; `editor_drawer_closing` plus its generation only keep the exit transition mounted. Opening/closing a drawer must never change pane layout width or send a terminal resize, and workspace/host switches reset the drawer. File/diff opens call `reveal_editor_drawer`; only the last-tab close clears it.
- Persistence files shared by several windows (`recents.json`, `ssh-sessions.json`, `settings.json`) are re-read and merged before each write; a whole-file write from one window must not erase another window's entries.
- `persist_layouts(cx)` only snapshots the live layout and schedules a debounced write; `flush_layouts` performs the merged atomic write. `layouts_flushed` is the baseline for the merge, so several debounced snapshots are written together and another window's entries survive. `Drop` and workspace deletion must flush synchronously; do not call `save_layout_store` directly from a feature.
- Pane/tab activation refreshes Git through `sync_git_async` (worker thread guarded by `git_async_generation`); never put `sync_git`/`refresh_git` back on the activation path. Branch, log and stash data are fetched only while the GIT panel is visible (`git_panel_visible`), and revealing the panel calls `refresh_git_visible_async`.
- The file watcher coalesces a 200 ms burst, drops the ignored trees on `Path` components before enqueueing, and bounds each batch at `MAX_WATCH_PATHS`. Above that bound the UI reloads the tree once and re-checks every open local editor instead of walking paths. Editor external-change `stat`/`read` runs on a worker; results are matched by `OpenFile::id` and the etag snapshotted before the check, and a result whose etag moved on (a save or reload while it ran) is discarded.
- Dragging a pane header swaps panes inside one tab through `Layout::swap_panes` (`drop_pane_drag`); the view never edits the split tree. The drag payload is `PaneDrag`, deliberately a different type from `FileDrag`, so a file drop and a pane drop can never trigger each other. The drop target is derived per pane from its own bounds (`pane_is_drag_target`), and a hint is painted only while `cx.has_active_drag()` is true.
- Closing a workspace that still has unsaved local buffers is refused; deletion of a file/directory that has a dirty editor under it is refused. Both are deliberate data-loss guards.
- The right dock (FILES/SEARCH/GIT), editor, terminal search, command palette and Git actions branch on the **active pane**: local pane → `LocalFs`/`cob-git`; SSH pane → `RemoteFs`/`git -C` through `SshControl::exec`. The two branches must reach the same result: remote staging uses `add -A -- <paths>` (deletions included), smart commit stages only the filtered paths, a failed commit keeps the message, and Commit & Push pushes after the commit lands. Build such command lines with a pure function (e.g. `remote_commit_command`) so they can be unit-tested.
- File writes (local and remote) are "temp file in the same directory → rename over the target". Never delete the target first; a failed rename must leave the original untouched. Remote etags hash the content, matching the local `mtime-size-sha1[:12]` scheme, and a conflict is surfaced as the Reload/Force banner, not a string error.
- FS **mutations** (delete/rename/copy) resolve the parent only and use `symlink_metadata` on the final component: a symlink is moved/removed as a link, never as its target. Reading a top-level symlink as a copy source is refused.
- All app input fields use the shared `ui/text_field.rs`; all colors come from `theme::ThemeSnapshot` (`self.theme.*` in app code, a `&ThemeSnapshot` parameter in free render helpers, `theme::snapshot()` inside components that cannot receive one); `theme.rs` owns the type and the only file allowed to hold colour literals. `CobDeckApp::apply_theme` is the single entry point for a theme change. Anything cached across frames (FILES rows, badges, session state) stores a `cob_theme::Tone` (or `(tone, inherited)`) and resolves it with `theme.tone(..)` at paint time — never a resolved `u32` in a model or a cache key. Syntax colours come from `theme.syntax()`; the small scanner in `src/syntax.rs` labels Markdown code and diff text. All user-facing strings go through `CobDeckApp::tr(en, zh)` (or `tr_status`/`tr_command`) so English and Chinese stay in sync.
- There are two font sizes. `settings.font_size` is the **terminal** cell size, pushed only through `TerminalStyle`. `settings.ui_font_size` is the interface size: `CobDeckApp::render` sets the window rem base to `16 * ui_font_size / 14`, so every rem-based (`text_sm`/`text_xs`/`rems`) UI size, including the editor (`text_xs`) and diff, scales together. A fixed UI size that must scale uses `ui::ui_size(base)` (rem) in render code without a window, or `CobDeckApp::ui_px(base)` where hit testing needs `Pixels`; geometry measured from text (editor char width/line height/gutter) must derive from `window.rem_size()` so clicks stay aligned. **Dialogs and popups do not follow the setting**: every modal surface is wrapped in `ui::rem_scope::dialog` in the render assembly (the list mirrors `KeyboardOwner::is_modal`), keeping its card geometry and text at the reference size instead of crowding or reflowing while the user adjusts the setting. Wrap a new modal there; a `deferred` child must be wrapped inside the `deferred` call, not outside it, because its prepaint runs in a later pass. The dock rail's 9 px labels are deliberately fixed to its 46 px geometry.
- Interaction styling lives only in `ui/kit/` (`row`, `button`, `overlay`, `tabs`, `surface`, `select`, `slider`, `splitter`) — the same rule as `ui/text_field.rs` for inputs. Feature modules pass semantic state (`RowProps`/`RowState`), a `Tone`, a label and callbacks; they never write `.hover(`, `cursor_pointer()` or a selected background themselves (`interaction_styling_lives_in_kit` scans `app/**` and fails on any of them). Extend the kit for a new look instead of copying a row/button. List keyboard semantics come from `kit::classify_key`/`RowNav`; FILES, GIT, SEARCH and the SSH picker all use that one state machine, and each list needs a focus handle (`files_focus`, `git_focus`, `search_focus`, `ssh_picker_focus`) before `capture_key` will route arrows/Enter to it.
- A theme's `[material]` declares intent only: `apps/desktop/src/backdrop.rs` picks the implementation per OS (DWM system backdrop on Windows 11 22H2+, the legacy accent policy on Windows 10, GPUI vibrancy on macOS), falling back to the accent policy when DWM rejects the call. Chrome painting is gated on `backdrop_active`, the *actual* result, so a failed backdrop paints solid planes instead of a see-through window; `sync_window_material` is still the single place that pushes it.
- Motion lives only in `ui/motion.rs` and is only for small floating surfaces (command palette, dropdown menus) and the editor drawer container. The terminal, editor/diff content, lists and dialogs must stay unanimated; the drawer only slides/fades its container. `MotionSpec` is theme data (`[motion]`), but `reduced_motion()` and the `FrameBudget` P95 gate (8 ms, sticky `motion_degraded`) can always switch it off. Elevation/shadow colours, the text-field focus ring and the floating-surface gradient/highlight go through `ui/material.rs` and `ThemeSnapshot::shadow` — never a shadow colour literal. New theme keys must also be added to `docs/theme.schema.json`; `the_published_json_schema_matches_the_parser_keys` fails if the schema drifts from the parser. The theme directory is reloaded on opening Settings by comparing a directory fingerprint (`theme::reload_if_changed`, no watcher); `COBDECK_THEME_DIR` overrides the directory for automation.

### SSH and remote windows

`cob-ssh::connect` verifies `~/.ssh/known_hosts` (unknown hosts require explicit `accept_unknown_host_key`; changed keys are always rejected), authenticates by password or private key, with a keyboard-interactive fallback that reuses the password, then requests a PTY + shell on one channel. The SSH form's OneKey method resolves a reusable label/user/password entry to password authentication; the transport has no SSH-agent path. `SshControl` opens independent exec/SFTP channels on the same connection for remote files, Git, search and agent discovery. All channels must be drained: russh's per-channel queue is bounded.

SFTP transfers go through `RemoteFs::upload_stream`/`download_stream` (64 KiB chunks, cancellation flag, uploads write a sibling temp file and rename, partial files are removed), but there is **no user-facing transfer entry point**: drag-and-drop upload/download (S7), the `TRANSFERS` strip, `drag_out.rs`, `transfer.rs` and the FILES context menu's **Download file…** were all removed on 2026-11-07 by product decision. Remote files are opened and saved through the editor only. Do not reintroduce any of them without an explicit request.

A successful connection does **not** add an SSH pane to the current local workspace. From a local window, `app/remote.rs` calls `App::open_window` and creates a `RemoteWindow` (from a remote window it may instead join that window — see "Multi-host remote windows"):

- the workspace root is a remote absolute path; its `state.json`/`layouts.json` live under `remote/<user>@<host>-<port>/`;
- a window reuses the host's last active workspace when it has one; a host with no saved workspace opens `pwd` (`~`) instead. The folder picker is only an SFTP fallback. The initial connection becomes the first tab and enters the workspace root with one `cd` only when it differs from `~`; a new home workspace writes nothing;
- a new tab starts in the workspace root; a split starts in the source pane shell's live cwd, probed with `SshControl::probe_shell_cwd` (PS snapshot → interactive shell PID → `readlink /proc/<pid>/cwd`, `lsof` or `pwdx`), falling back to the workspace root. Each tab/split calls `connect_session` with the window's `SshConfig`; separate connections preserve "one connection, one login shell" so `probe_agent` is not polluted by sibling shells;
- the window-level `SshControl` is used only by the folder picker until an active pane has its own `RemoteFs`.

`last-session.json` records the last active window. On startup `main` restores a local window, or reconnects the saved remote host and reopens its last active remote workspace; failed/missing credentials fall back to a local window with the SSH form prefilled. The restore loader's `Drop` skips local state writes if restoration did not complete. The remote record also carries the window's other hosts (`hosts`), which come back as disconnected rows without connecting; only the active host is restored.

#### Multi-host remote windows

`multi_host_window` (default off) decides whether a new connection made **from a remote window** joins that window or opens another one; connecting from a local window always opens a remote window. A host that is already one of the window's rows always reconnects into it.

- `app/hosts.rs` owns the registry. `HostIdentity`/`HostId` is `user@host:port`; `active_host` survives a disconnect, and `remote_window` (set by the constructor) is what `is_remote()` reads — never `remote.is_some()`, or an offline host would fall back to local behaviour.
- The active host's per-host state is the flat fields (`remote`, `workspaces`, `spaces`, `stored_layouts`, `workspace_states`, `state_path`, `command_history`, `remote_agents*`). Every other host's copy is a `HostState` inside `HostSlot`; `HostState::take_active` / `install` swap them whole, mirroring `SpaceRuntime`. Do not add a per-host field to `CobDeckApp` without putting it in `HostState` too, and do not read another host's state from the flat fields.
- `host_order` lists all hosts (active included); the active host is never in `hosts`. A background host's remembered active workspace lives in its `spaces`; a disconnected host has no live spaces (layouts stay in `stored_layouts`).
- Async remote work must carry its `HostId` and drop its result when the active host changed (`finish_remote_connection`, `ensure_remote_workspace`), or a late connection/SFTP backend can be installed into another host's layout. Host switches bump `remote_home_generation` and kill `pending_remote_session`.
- The sidebar draws host rows only when the window has more than one host; with one host the flat list is unchanged. Host actions are right-click only (new workspace / disconnect / close all / move to new window), and every destructive one goes through `pending_host_action` + the confirm dialog. Workspace rows have no `×`; closing goes through `Workspace { host, id }` + `pending_workspace_close`.
- "Move to new window" is a handover, not a reconnect: `pop_out_host` moves the `HostSlot` (live `SpaceRuntime`s, `Entity<TerminalView>`, `SessionHandle`s, editors) into `CobDeckApp::new_handover`. `PaneRuntime.subscription` holds the root's view subscription so it can be dropped and re-created in the new window; `next_id` must be pushed past every moved layout id. The old window switches to a remaining host or closes.

Remote and local should behave the same; when adding a file/editor/Git/search feature, implement both sides or explicitly mark the gap.

### Agent status

Agent attribution is **process-only** — typed commands never create an agent. `cob-session/src/process.rs` scans descendants of the pane's shell every 750 ms (Windows Toolhelp + `NtQueryInformationProcess` command lines; Linux `/proc`; macOS local enumeration is unsupported). The whole-process snapshot is shared by every watcher (1 s TTL) and command lines are cached (2 s), so N panes cost roughly one snapshot per second instead of N. Only the pane's own subtree is copied and classified. SSH panes are probed every 2 s through an exec channel (`sh -c 'echo $$; ps …'`) — 5 s on a software renderer, backing off to 15 s after a minute with no agent — locating the connection's sshd root among the shell's siblings. `cob-agent` identifies direct executables, node/bun/python script hosts and shell wrappers, deepest match wins. Screen manifests (Claude Code, Codex, Gemini, OpenCode, Cursor, Amp) are versioned TOML data under `<state>/agent-detection/`; multiple files may share an agent id and use optional exact `agent_versions` or semver `applies_to` conditions. Local and SSH watchers probe the running client's `--version`; version-specific manifests are never selected for an unknown or mismatched version. A generic manifest is used as fallback with a diagnostic warning, while no generic manifest yields `Unknown`, not `Idle`. Manifests hot-reload recursively within about one second, and rule changes force fresh screen evaluation. OSC 7501/133 remain authoritative. Details, schema and rollout stages are in `docs/AGENT-STATUS.md` and `docs/AGENT-MANIFESTS.md`.

## Conventions and gotchas

- **Product identity lives only in `cob-brand`** (`NAME`, `SLUG`, `STATE_DIR_ENV`, `LOG_FILE`, …). Never hardcode "CobDeck"/"cobdeck"; the legacy `hive-deck` slug is migration-only and must never be written.
- Code comments and doc comments are English; UI copy is bilingual via `tr`; README and `docs/` are Chinese. Keep that split.
- Tokio runs only on `crate::runtime::runtime()`. A GPUI `cx.spawn`/`cx.spawn_in` future is driven by GPUI's executor and has **no Tokio reactor**, so `tokio::time`, `tokio::join!` over timers or `tokio::spawn` there panics with "there is no reactor running" — and a panic on that executor is non-unwinding, so it aborts the whole app. Run remote work in `runtime::runtime().spawn(...)` and send the result back through an `async_channel` to the GPUI future, as the split and pane-workspace paths do.
- Filesystem APIs accept only workspace-relative paths; containment is checked with canonicalized paths, not string prefixes. `cob-git` rejects drive-absolute paths, ADS (`a:b`) and `..` lexically, then canonicalizes the deepest existing ancestor of every read/write path so a symlinked component cannot escape the work tree. Git uses argv (never a shell), pathspecs over stdin and strict revision/branch validation. Hunk operations take a `FileDiff` plus a hunk index, and `GitHunk` operations use the path/side captured at parse time, so a hunk cannot be applied to another diff. Secrets (SSH password, key passphrase and OneKey password) are stored as `cob-secret::Ciphertext` (DPAPI on Windows only), a type that cannot be built from plaintext, and must never be logged or echoed. Signing certificates (`*.pfx`, `*.cer`, `certs/`) are ignored by Git; never commit a private key.
- Keyboard ownership is centralised in `CobDeckApp::modal_is_open` (`app/panes.rs`): every dialog/popup/menu must be listed there, because both the FILES key handling and the global shortcut dispatch are gated on it. Application shortcuts, including single chords and two-step prefixes, come only from `AppSettings::shortcuts`; the default palette chord is `Ctrl+Shift+P`. A focused terminal leaves unchanged bare `Ctrl+letter` defaults to readline, but an explicitly customized app binding takes precedence.
- One quoting rule: `cob_session::posix_quote` (the app's `shq` delegates to it). Do not hand-roll quoting for remote commands; `git -C`, grep and `cd` all go through it.
- Dock commands have one entry point: `toggle_dock_tab` / `show_dock_tab` / `toggle_dock_visible` in `app/dock.rs`. The rail buttons, the command palette and the shortcut must call these instead of assigning `show_dock`/`dock_tab` directly.
- The SSH entry is the workspace header's `+` menu, the workspace list's blank-area right-click, and the command palette. SSH has no application shortcut. The rail has **no** SSH button and its remote dot was deleted on 2026-11-18 (`design/ssh-entry/`); the rail bottom is `⚙ 设置` only. Do not reintroduce a separate SSH button, and do not change the add-workspace dialog or the SSH picker content when touching these entries.
- The GIT panel row model (`GitPanelRow`) carries its `GitFile`, its section's ordered path list and the drag payload as `Rc`s; `app/scm.rs` must not re-scan `git_status.files`, re-clone a section's path list or collect the selection per painted row. Selection changes bump `git_rows_revision` because the drag payload is part of the model. `ScmViewState::is_selected` is O(1) through the per-section membership index maintained by `Selection`; add no second selection container. A file row builds its action buttons only when it is the hovered row (`git_hovered_row`: list bounds from prepaint + scroll offset + the uniform row height), and the fixed-width action slot keeps the name column stable.
- Search walks are cooperative: `cob_fs::Cancellation` is passed into `LocalFs::find_with_timeout_cancelled` / `cob_search::search_cancellable`, and a query change (or a closed SEARCH panel) cancels the running walk before the next one is debounced. The palette's `?term` content search has the same 180 ms debounce and cancellation; ordinary quick-open stays immediate. A remote `grep` cannot be interrupted — its output is discarded when the flag is set.
- Per-frame models are cached by a revision counter, never rebuilt on every paint: the SEARCH panel groups hits into `SearchRowsCache` (keyed by `FileSearchState::view_revision`, bumped when the results or `collapsed_files` change), the Markdown preview caches the parsed `Vec<Block>` per `(tab id, version, length)` in `markdown::PreviewCache` and renders them through a virtualized `gpui::list` (`preview_list`, one item per top-level block, so only visible blocks are built) — those blocks already carry their inline emphasis spans, link targets and code tokens, so `markdown::render_block` must stay a pure element builder and never call `inline()`/`scan_line()`, a new block variant must be filled in by `parse()`, and `markdown::link_offsets` must stay a whole-document prefix sum — and the diff list caches `Vec<DiffListRow>` against `DiffView::rows_revision` (bumped by `update_working_text` and gap toggles). A new input that changes one of these models must bump the matching revision, or the UI paints stale rows. The multi-line `TextField` follows the same rule: `shaped_lines` caches the wrapped `ShapedLine`s under `(value_revision, width, font, colour)`, and every mutation of `value` must go through `touch()`.
- Dialog and menu bodies are rebuilt on every frame while they are open, so their data is prepared once: `HunkView::previews` holds the split, classified hunk body, `Connections::sorted_sessions` caches the most-recently-used SSH rows (including labels), and context-menu actions share their selection through an `Rc` and clone only inside the click handler.
- Render paths borrow: `active_file()` and `active_remote_ref()` return references, and `git_file_row`/`editor_line_element` take them as such. Cloning an `OpenFile` copies its buffer **and** up to 100 undo snapshots of it; cloning an `RemoteFs` allocates a root and an excludes list. Do that only in action handlers.
- Remote images are decoded from temp copies under `%TEMP%/<slug>-remote/`; go through `image_cache::dir()` for the path, and `image_cache::prune` (run at startup) keeps the directory bounded. The copies are content-addressed and never reused once their tab closes.
- Windows DPI: the app enables PerMonitorV2 and uses **logical pixels**; do not divide layout sizes by `scale_factor()`. The titlebar logo is deliberately a PNG because GPUI 0.2.2's embedded-SVG path renders the accent color wrong.
- `profile.release` sets `debug-assertions = false` so GPUI compiles its HLSL at build time and embeds the bytecode in the exe; runtime never reads `shaders.hlsl` from the build machine's Cargo registry. `scripts/env.ps1` supplies `fxc.exe` (a real SDK one if present, otherwise the minimal `scripts/fxc-shim.rs` shim over `d3dcompiler_47.dll`), so a release build needs no Windows SDK. Do not turn assertions back on: it would silently restore the registry-path dependency that broke portable releases.
- `apps/desktop/build.rs` embeds the Windows icon from `resources/cobdeck.rc` at resource id 1 (GPUI loads that id).
- `.cargo/config.toml` links the Windows GNU target with `rust-lld`; `rust-toolchain.toml` pins stable, workspace edition is 2024 and MSRV 1.90.
- The root `package.json` only installs `bmad-method` (documentation/process tooling). `npm` is not part of building or running CobDeck.
- Git history uses conventional-ish subjects (`feat:`, `refactor!:`), sometimes with Chinese bodies.

## Where to read more

- `README.md` — project overview, quick start and links to the detailed docs.
- `docs/USAGE.md` — complete feature list and keyboard/mouse behavior.
- `docs/BUILD.md` — Windows/Linux/macOS prerequisites, scripts, tests, signing and release caveats.
- `docs/LIMITATIONS.md` — the full list of known limitations and unimplemented items.
- `docs/PRD.md` — the original product requirements (copied verbatim).
- `docs/PRODUCT.md` — confirmed product intent, the native+SSH architecture decision, PRD mapping and the guardrails future refactors must preserve.
- `docs/ARCHITECTURE.md` — crate boundaries, session data flow, resize ordering, SSH, remote window model, thread model.
- `docs/THEMING.md` — theme/display isolation design and phased TODO: token model, runtime theme packs, `cob-theme` crate, model color removal, metrics guardrails.
- `docs/RESIZE.md` — why the single-actor design replaced snapshot replay, with the regression-test evidence.
- `docs/MIGRATION.md` — Web→native capability map and the invariants inherited from the old implementation (layout, session metadata, agent heuristics, file/Git safety rules).
- `docs/AGENT-STATUS.md` — process attribution, SSH remote probing, screen manifests, status judgment order and coverage matrix.
- `docs/VSCODE-PARITY.md` — Explorer / editor / search / SCM alignment design, phase plan and REA evidence.
- `docs/VSCODE-PARITY-TODO.md` — remaining Explorer / SCM / search / editor work plus terminal quality (P8), prioritized.
- `docs/LIBGHOSTTY-VT.md` — libghostty-vt 换核的评估与 S0 实测；`docs/LIBGHOSTTY-VT-TODO.md` — 待验证与未完成清单（已合入 master；`vt-ghostty` 现在是默认内核，无 vendored 库的目标构建时回退 alacritty，`-Alacritty` 可显式切回）。
- `docs/CODE-REVIEW-2026-11-01.md` — the 2026-11-01 review, the per-finding verdicts and fix status, and §9.7's done/todo overview (encapsulation Phase 3, performance backlog, remaining P1 IDs). Update it when picking up one of those items.
- `docs/PERF-AUDIT-2026-11-10.md` — software-render (WARP) cost audit with per-finding IDs and status; `docs/PERF-NO-GPU-2026-11-12.md` — measured frame-cost fixes and the splitter-drag attribution; `docs/PERF-VERIFY.md` — the manual visual-verification checklist (use `COBDECK_FORCE_SOFTWARE=1`).
- `docs/SSH-CONNECTION-REUSE.md` — **proposal only, not implemented**: one re-connectable transport per remote window instead of one full SSH connection per shell pane. The current code still builds a connection per tab/split, and that shape is what keeps `probe_agent`/`probe_shell_cwd` correct.
- VS Code parity is a means, not the product goal: when a parity refactor would change the agent-centric remote workflow in `docs/PRODUCT.md`, stop and preserve the product intent.
