# Deferred Work

## Extract a reusable `cob-term-gpui` GPUI terminal component

Status: completed 2026-12-09. Renderer consolidation completed 2026-12-11.

Source: architecture review after the 1.0 terminal interaction alignment.

Current gap:

- `gpui-kit` 0.11 and `gpui-component` 0.11 do not provide a terminal component.
- `crates/cob-terminal-ui` only owns immutable frame painting, selection geometry,
  grid metrics, scrollbar helpers and link hit testing.
- Terminal interaction remains duplicated between
  `apps/desktop-v1/src/terminal_pane.rs` and
  `apps/desktop/src/ui/terminal_view.rs`.
- `TerminalPane` currently combines reusable widget behavior with app-specific
  local/SSH transport, pane lifecycle, Agent state and window events.

Implemented:

- Added `crates/cob-term-gpui`, owning terminal frame subscription, keyboard/IME,
  selection/copy/paste, history suggestions, search, context-menu requests and
  scrollback input.
- Both `apps/desktop/src/ui/terminal_view.rs` and
  `apps/desktop-v1/src/terminal_pane.rs` are now thin adapters. The 1.0 adapter
  keeps PTY/SSH transport, reconnect, Agent polling and pane lifecycle only.
- Terminal chrome is derived from the gpui-kit global theme. The ANSI palette
  remains explicit because gpui-kit does not model terminal colours.

Target boundary (renderer moved into `cob-term-gpui` on 2026-12-11):

- Keep `cob-term-core` as the VT/model and input-protocol layer.
- Keep `cob-session` as the local PTY/SSH session actor.
- Keep the immutable-frame renderer, paint cache and pointer helpers in
  `cob-term-gpui` as private modules with stable root re-exports.
- Keep `cob-term-gpui` as the reusable high-level GPUI terminal widget. It owns
  keyboard/IME, selection/copy/paste, history suggestions, search and context
  menu behavior without depending on `Prefs`, workspace models or SSH forms.
- Reduce `desktop-v1::TerminalPane` and 0.x `TerminalView` to thin adapters that
  implement a stable terminal backend/config contract.

Suggested migration:

1. Define `TerminalViewConfig`, `TerminalBackend` and outgoing terminal events.
2. Move pure interaction/state helpers behind unit tests first.
3. Move the GPUI view and input handlers into `cob-term-gpui`.
4. Switch 1.0 to the component while preserving the terminal correctness contract.
5. Switch 0.x to the same component and delete the duplicate interaction code.

Acceptance signal:

- Both desktop shells build their terminal panes from `cob-term-gpui`.
- Tab completion, Right history acceptance, IME, mouse reporting, search,
  selection policies and clipboard behavior have one implementation.
- `cob-term-gpui` has no dependency on 1.0 preferences or workspace application state.

## Upgrade gpui-kit to 1.1 and move to official GPUI 0.3.0

Status: deferred 2026-12-24 (dependency review on 2026-12-23; user asked to
schedule the switch on `develop`).

Source: dependency review of the 0.2.6 GPUI stack.

Current gap:

- `apps/desktop` uses `gpui-kit` 0.11 with the `gpui-fast` feature and aliases
  `reqwest` to `gpui-pre-reqwest` 0.12.15.
- `crates/cob-term-gpui` directly depends on
  `gpui = { package = "gpui-fast", version = "=0.1.19" }` and `gpui-kit` 0.11
  with `gpui-fast`.
- `gpui-base` 0.11 makes `gpui-pre` 0.3.14 a non-optional dependency, so the
  active graph compiles two GPUI engines (25 `gpui-*` crates; 874 active crates
  in `cargo tree -p cobdeck`).
- `gpui-kit` 1.1.0 (1.0 stable released 2026-12-14) keeps the `gpui-pre`
  feature name but selects the official standalone GPUI 0.3.0 crates
  (`gpui`, `gpui_platform`, `gpui_platform_windows`, `gpui_renderer_d3d11`,
  ...). Since gpui-kit 0.12 a `gpui-fast` build skips the upstream engine, so
  either backend gives one engine.

Probe findings (throwaway worktree, already removed):

- Dependency resolution succeeded with gpui-kit / gpui-base / gpui-component
  1.1.0, official gpui 0.3.0, `tree-sitter` 0.27.3,
  `bca-tree-sitter-tcl` 2.7.0 and plain `reqwest` 0.12.28. Active crate count
  dropped from 874 to 788; `Cargo.lock` package count 990 to 964 (optional
  `gpui-fast` packages remain recorded in the lockfile but are not compiled).
- Official gpui 0.3.0 requires Rust 1.100+ (`gpui` v0.3.0 pins toolchain
  1.100.0; gpui-kit 0.13 release notes also state Rust 1.100 minimum).
  Stable on this machine is 1.99.1: `gpui-macros` 0.3.0 and
  `gpui-pre-macros` 0.3.16 fail on unstable `trim_prefix_suffix`, and
  `gpui` 0.3.0 fails on unstable `drop_guard`.
- `scripts/fxc-shim.rs` only implements the old `/Fh` + `/Vn` C-header
  interface. `gpui_renderer_d3d11` 0.3.0 invokes `fxc` with
  `/Fo <out.cso>` and expects raw DXBC files (`/Od /Zi` for debug, `/O3` for
  release). The probe needed `/Fo` support in the shim to get past the shader
  build script.
- gpui-kit 0.13 makes `open_window` asynchronous: it returns
  `Task<Result<(AnyWindowHandle, Entity<V>)>>` with a `'static` builder.
  Besides `main.rs`, three `app.rs` call sites match on the result
  synchronously (host handover, workspace handover, remote window open); the
  latter two use failure to roll back state or show a notification, so they
  need async result handling, not just `.detach()`.
- Other breaking changes to account for: dialogs return `DialogId`;
  tree-sitter 0.26 to 0.27 types; `IconName` is `#[non_exhaustive]`;
  `TextMark` and `BlockNode` gained fields.
- Official gpui 0.3.0 no longer pulls any reqwest (`gpui_http_client` is only
  the trait), so `gpui-pre-reqwest` can become plain `reqwest` 0.12. Only
  `apps/desktop/src/updates.rs` uses it directly.
- Official gpui 0.3.0 already includes the Windows IME fix (no
  `VK_PROCESSKEY` restore; `keyboard.rs` matches gpui-fast 0.1.24), DWM
  backdrop handling and the vsync/draw coordinator. It does not include
  gpui-fast's software-adapter partial redraw
  (`gpui-fast-d3d11/src/fast/partial.rs`), demand-driven frame scheduling
  (`gpui-fast-windows/src/fast/frame_schedule.rs`) or beyond-window
  popups/menus. On WARP / no-GPU machines the official backend will redraw
  whole windows and wake every vsync.

Migration:

1. Update Rust to 1.100+ (`rustup update stable`; 1.100.1 is available) and
   record the new minimum in the toolchain/workspace metadata and docs.
2. Update `apps/desktop/Cargo.toml`: `gpui-kit` 1.1 with `gpui-pre` (or
   `gpui-fast`), dev-dependency 1.1, plain `reqwest` 0.12,
   `tree-sitter = "=0.27.3"`, `bca-tree-sitter-tcl = "=2.7.0"`. Update
   `crates/cob-term-gpui/Cargo.toml` to `gpui = "=0.3.0"` (or the kit facade)
   and `gpui-kit` 1.1 with the matching backend feature.
3. Extend `scripts/fxc-shim.rs` for `/Fo` `.cso` output and the debug flags
   (keep or retire the legacy header path), and update its comments/tests.
4. Migrate async `open_window` calls, dialog return values and any GPUI API
   drift; run `cargo check -p cobdeck --all-targets`,
   `cargo test -p cobdeck`, `cargo fmt --all -- --check` and
   `scripts/check-layers.ps1`.
5. Choose the backend after A/B testing with `scripts/partial-redraw-test.ps1`
   on WARP: official `gpui-pre` (0.3.0) or gpui-kit 1.1 `gpui-fast`
   (0.1.24, keeps partial redraw, demand scheduling and beyond-window
   popups). Switching backends is one Cargo feature, so the migration itself
   is shared.
6. Update `CLAUDE.md`, `docs/ARCHITECTURE.md`, `docs/GPUI-FAST.md`,
   `docs/GPUI-KIT.md` and `apps/desktop/README.md`, which still describe
   gpui-fast 0.1.19 / gpui-kit 0.11.

Acceptance signal:

- The active dependency graph has a single GPUI engine, with no gpui-pre
  0.3.14 snapshot and no duplicate gpui-fast + gpui-pre build.
- Windows GNU debug and release builds and tests pass on Rust 1.100+, using
  either the Windows SDK `fxc.exe` or the updated shim.
- WARP / no-GPU frame measurements are recorded and the chosen backend
  documented with that evidence.
- `gpui-pre-reqwest` is gone and docs no longer claim gpui-fast 0.1.19.
