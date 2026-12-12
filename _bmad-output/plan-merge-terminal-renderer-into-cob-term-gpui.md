---
title: 'Merge the terminal renderer into cob-term-gpui'
type: refactor
ticket: ''
created: '2026-12-10'
status: built
baseline_revision: '2c703d58a4b21ab745a0ebe580c1eb02c21113ec'
route: full
route_source: auto
risk: medium
review: quick
review_source: pinned
lenses_ran: [quick]
review_loop_iteration: 0
context:
  - CLAUDE.md
  - docs/1.0-REFACTOR.md
  - docs/GPUI-KIT.md
---

<frozen-after-approval reason="human-owned intent — do not modify unless human renegotiates">

## Intent

**Problem:** The terminal frame renderer and pointer helpers still live in a separate `cob-terminal-ui` crate even though `cob-term-gpui` is now the shared terminal widget. Both desktop shells therefore retain an extra direct dependency, and `cobdeck-v1` has two dependency paths to the renderer.

**Approach:** Move the immutable-frame renderer, paint cache, selection and scrollbar helpers, and their tests into `cob-term-gpui`; preserve their public API through `cob-term-gpui` re-exports; update both shells and remove every direct `cob-terminal-ui` dependency and crate reference.

## Boundaries & Constraints

**Always:** Preserve terminal rendering and interaction behavior, immutable `Frame` consumption, public type/function semantics, and all existing renderer and interaction tests.

**Never:** Change terminal protocol, session ownership, paint geometry, selection/clipboard semantics, scrollbar behavior, theme pins, or unrelated parallel-session edits. Do not leave compatibility shims that reintroduce `cob-terminal-ui`.

## I/O & Edge-Case Matrix

| ID | Scenario | Input / State | Expected Output / Behavior | Error Handling |
|----|----------|--------------|---------------------------|----------------|
| C1 | Renderer ownership | A shell paints an immutable `Frame` | It imports the same `TerminalElement` API from `cob-term-gpui` | Compilation fails if the old module path remains |
| C2 | Dependency cleanup | `cargo tree -p cobdeck-v1 -i cob-terminal-ui` after merge | No package or dependency path exists | Non-zero inverse-tree result is expected |
| C3 | Behavior preservation | Existing layout, selection, wrapping, scrollbar, and paint tests run | All migrated tests pass without behavior changes | Any failure blocks completion |
| C4 | Parallel edits | Unrelated application files are dirty | Those changes remain byte-for-byte untouched unless a true compile conflict requires a minimal integration edit | Report any required overlap |

</frozen-after-approval>

## Code Map

- `crates/cob-terminal-ui/src/lib.rs` — owns `Selection`, `TerminalElement`, `TerminalPaintCache`, metrics, paint logic, and 12 tests; move this implementation into a `cob-term-gpui` renderer module.
- `crates/cob-terminal-ui/src/interaction.rs` — owns `ScrollbarBase`, hit/thumb/offset helpers, link/selection/caret helpers, and 7 tests; move unchanged apart from module imports.
- `crates/cob-term-gpui/src/lib.rs` — owns `TerminalView`; currently imports renderer APIs at line 39 and a test helper at line 3506. Re-export the migrated APIs and use crate-local paths.
- `crates/cob-term-gpui/Cargo.toml` — already has `cob-term-core`, `cob-brand`, GPUI, regex indirectly through the old crate; remove `cob-terminal-ui`, add direct `regex` only if compilation proves it is needed.
- `apps/desktop/src/ui/terminal.rs` — 0.x compatibility re-export from `cob-terminal-ui`; retarget to `cob-term-gpui`.
- `apps/desktop/src/ui/scrollbar.rs` — 0.x `ScrollbarBase` re-export; retarget to `cob-term-gpui`.
- `apps/desktop/Cargo.toml` and `apps/desktop-v1/Cargo.toml` — remove direct `cob-terminal-ui.workspace = true`; keep `cob-term-gpui`.
- `Cargo.toml`, `Cargo.lock` — remove the workspace member and path dependency; regenerate only the manifest/lock delta caused by crate deletion.
- `.github/workflows/terminal-kernel.yml` — remove obsolete path filters and the standalone renderer test job; keep `cob-term-gpui` coverage.
- `docs/1.0-REFACTOR.md`, `docs/GPUI-KIT.md`, `apps/desktop-v1/README.md` — replace current-boundary references with `cob-term-gpui` and mark the registered TODO complete.
- `apps/desktop-v1/locales/ui.yml`, `apps/desktop-v1/src/app.rs`, `apps/desktop-v1/src/connections.rs` — active parallel-session changes; do not edit.

## Tasks & Acceptance

**Execution:**
- [x] `crates/cob-term-gpui/src/renderer.rs` — move the frame renderer and paint cache here; keep symbols, geometry, and tests behaviorally identical.
- [x] `crates/cob-term-gpui/src/interaction.rs` — move selection/scrollbar helpers here; update only intra-crate imports.
- [x] `crates/cob-term-gpui/src/lib.rs` — declare and publicly re-export the two modules; switch widget and test imports to crate-local paths.
- [x] `crates/cob-term-gpui/Cargo.toml` — declare direct dependencies needed by the migrated modules and remove `cob-terminal-ui`.
- [x] `apps/desktop/src/ui/terminal.rs` and `apps/desktop/src/ui/scrollbar.rs` — retarget the 0.x compatibility re-exports to `cob-term-gpui`.
- [x] `apps/desktop/Cargo.toml` and `apps/desktop-v1/Cargo.toml` — remove direct renderer-crate dependencies.
- [x] `Cargo.toml` and `Cargo.lock` — remove the obsolete workspace package and dependency entries.
- [x] `crates/cob-terminal-ui/**` — delete the crate after all consumers and tests use `cob-term-gpui`.
- [x] `.github/workflows/terminal-kernel.yml` — consolidate renderer coverage into the `cob-term-gpui` job and remove obsolete paths.
- [x] `docs/1.0-REFACTOR.md`, `docs/GPUI-KIT.md`, and `apps/desktop-v1/README.md` — record the new ownership and completed TODO without rewriting historical evidence.

**Acceptance Criteria:**
- C1: WHEN either desktop shell compiles, it shall obtain renderer and scrollbar APIs from `cob-term-gpui`.
- C2: WHEN inspecting `cobdeck-v1`'s dependency tree for `cob-terminal-ui`, no dependency path shall exist.
- C3: WHEN the migrated renderer/interaction tests and both shell terminal tests run, all previous behavior shall remain green.
- C4: WHEN reviewing the diff, the three named parallel-session files shall remain without task-related edits.

## Implementation Notes

- Moved the two former renderer crate sources into private `renderer` and
  `interaction` modules under `cob-term-gpui`; the root re-exports preserve
  `cob_term_gpui::TerminalElement`, `Selection`, `ScrollbarBase` and helper names.
- Added `regex` as an explicit `cob-term-gpui` dependency because the migrated link
  scanner uses it directly.
- Kept `ui::terminal` as the historical 0.x renderer surface and retargeted its
  imports to `cob-term-gpui`. The three parallel-session files named in the plan were
  not edited by this task.
- Verification: `cob-term-gpui` 60 passed; `cobdeck-v1` 148 passed; `cobdeck` 306
  passed with 3 pre-existing ignored tests; `check-layers`, rustfmt, locked
  metadata and the reverse dependency lookup passed.
- `cargo clippy -p cob-term-gpui --all-targets --no-deps -- -D warnings` passed.
  Strict clippy for the two application crates remains blocked by existing and
  parallel-session warnings outside this refactor, including `app.rs` and
  `tool_panel.rs`.
- Test executables require running outside the sandbox because this environment
  otherwise returns `STATUS_DLL_INIT_FAILED` before the Rust test harness starts.

## Plan Change Log

## Review Triage Log

- Quick reviewer unavailable: two fresh reviewer dispatches returned empty-context
  prompts rather than findings. Manual fallback review covered the staged
  rename-aware diff, public re-exports, both shell adapters, Cargo/workspace
  cleanup, CI/docs consistency, verification evidence and every matrix row; no
  defects were found.

## Design Notes

Use a renderer module rather than appending 1,600 lines to `cob-term-gpui/src/lib.rs`. `lib.rs` owns module declarations and public re-exports, while `renderer.rs` owns immutable-frame painting and `interaction.rs` owns pure pointer/selection helpers. This preserves the existing shallow public API, for example `cob_term_gpui::TerminalElement`, and prevents either shell from depending on module layout.

## Verification

**Commands:**
- `cargo test -p cob-term-gpui` — expected: all widget plus migrated renderer/interaction tests pass.
- `cargo test -p cobdeck-v1` — expected: the 1.0 shell terminal behavior stays green.
- `powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1 -Package cobdeck` — expected: the complete 0.x shell suite, including its terminal adapter, stays green.
- `powershell -ExecutionPolicy Bypass -File ./scripts/check-layers.ps1` — expected: crate boundaries pass and no stale crate is required.
- `cargo fmt --all --check` — expected: formatting passes.
- `cargo clippy -p cob-term-gpui --all-targets --no-deps -- -D warnings` — expected: no warnings in the migrated crate.
- `cargo tree -p cobdeck-v1 -i cob-terminal-ui` — expected: nonzero exit because the package no longer exists.
- `rg -n "cob-terminal-ui|cob_terminal_ui" Cargo.toml Cargo.lock apps crates .github docs` — expected: no current ownership or dependency references remain.
