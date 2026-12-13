---
title: 'Editor horizontal scrolling and Diff split/find navigation'
type: feature
ticket: ''
created: '2026-12-08'
status: built
baseline_revision: '09ad577b1278154e8f457a714644c667c2730d89'
route: 'full'
route_source: 'auto'
risk: 'medium'
review: 'quick'
review_source: 'pinned'
lenses_ran: [quick]
review_loop_iteration: 0
context:
  - 'docs/1.0-REFACTOR.md'
  - 'apps/desktop-v1/README.md'
  - 'CLAUDE.md'
---

<frozen-after-approval reason="human-owned intent - do not modify unless human renegotiates">

## Intent

**Problem:** The 1.0 editor defaults to soft wrapping, so long lines never
produce a horizontal scroll range. The diff tab exposes KIT's unified viewer
without the split-mode, previous/next-change, or find-and-jump controls shown
by the upstream example, making long or repetitive diffs harder to inspect.

**Approach:** Make the editor default to no soft wrap while offering an
explicit wrap toggle, and add a compact diff toolbar for Unified/Split,
previous/next change, and find with live highlights and quick jumps.

## Boundaries & Constraints

**Always:** Long unwrapped lines remain scrollable horizontally with the KIT
native scrollbar, wheel, and keyboard paths. Switching diff mode preserves the
user's useful position through KIT's state. Find must locate matches on both
diff sides, highlight them, show the active match count, and support
Enter/Shift+Enter plus buttons for jumping. Existing selection, copy,
context-expansion, syntax highlighting, remote loading, and save behavior
remain intact.

**Never:** Add hunk stage/discard actions, replace KIT's editor or diff
renderer, edit vendored dependency sources, or alter Git data loading.

## I/O & Edge-Case Matrix

| ID | Scenario | Input / State | Expected Output / Behavior | Error Handling |
|----|----------|--------------|---------------------------|----------------|
| REQ-01 | Editor overflow | Long line with wrapping disabled | Horizontal scrollbar and wheel/keyboard horizontal movement work | Line remains clipped by viewport, not data |
| REQ-02 | Editor wrap toggle | Click 换行 | Current pane switches soft-wrap mode without changing text or selection | Toggle reflects actual state |
| REQ-03 | Diff mode | Click Unified or Split | Viewer changes mode; selection and a useful source-line anchor survive | Unsupported single-column files remain single column |
| REQ-04 | Change navigation | Click up/down | View moves to previous/next changed group with KIT wrapping behavior | No change groups produces no movement |
| REQ-05 | Find update | Type query | All matching spans on both sides are highlighted and first match is revealed | Empty/no-match query clears highlights and reports 0/0 |
| REQ-06 | Find navigation | Enter, Shift+Enter, or arrow buttons | Active match advances/wraps and is revealed across folds/files | Count reflects current active index |

</frozen-after-approval>

## Code Map

- `apps/desktop-v1/src/editor.rs` -- `EditorPane` owns the KIT `EditorState`; initialize it with `.soft_wrap(false)`, keep a pane-local wrap flag, and place the toggle in the existing 32 px header.
- `apps/desktop-v1/src/diff_pane.rs` -- `DiffPane` owns `DiffState`; retain the generated patch, add a find input/match model, render the toolbar, and wire KIT's public `set_mode`, `next_change`, `previous_change`, `scroll_to_line`, and `span_highlights` APIs.
- `apps/desktop-v1/locales/ui.yml` -- add bilingual strings scanned by the existing locale coverage test.
- `gpui-base-0.11.0/src/input/base/state.rs` -- reference only: `soft_wrap` defaults true and `set_soft_wrap` updates wrapping without replacing the editor.
- `gpui-component-0.11.0/src/diff/state.rs` and `diff/mod.rs` -- reference only: split/change navigation and line reveal already exist; `DiffSpanHighlight` is the supported search-highlight hook.

## Tasks & Acceptance

**Execution:**
- [x] `apps/desktop-v1/src/editor.rs` -- construct the editor unwrapped, add a selected wrap toggle, and switch it through `set_soft_wrap` -- exposes KIT's native horizontal axis.
- [x] `apps/desktop-v1/src/diff_pane.rs` -- add the toolbar, diff mode state, change navigation, a query input subscription, patch-line match extraction, highlighting, active indexing, and Ctrl+F focus -- completes the requested review workflow.
- [x] `apps/desktop-v1/locales/ui.yml` -- translate all new labels, placeholders, and tooltips -- preserves bilingual UI and locale coverage.
- [x] `apps/desktop-v1/src/diff_pane.rs` -- unit-test patch match extraction, both diff sides, case-insensitive matching, and empty/no-match behavior -- proves find locations before UI wiring.

**Acceptance Criteria:**

- REQ-01: WHEN a long editor line exceeds the viewport, the system shall expose horizontal scrolling in the unwrapped mode.
- REQ-02: WHEN the user toggles editor wrapping, the system shall change only presentation and retain buffer state.
- REQ-03: WHEN the user selects Unified or Split, the system shall update the diff presentation through KIT state.
- REQ-04: WHEN the user requests the previous or next change, the system shall reveal the corresponding changed group.
- REQ-05: WHEN the find query changes, the system shall highlight every match present in the patch and reveal the first.
- REQ-06: WHEN the user advances or reverses find, the system shall reveal and report the active match with wraparound.

## Implementation Notes

- `DiffPane::new` now needs the owning `Window` so it can create the find
  `InputState` and register the `Diff`-scoped `Ctrl+F` binding. The three app
  restore/open call sites pass their existing window.
- Search parses only the retained unified patch body and uses KIT's public
  `DiffLinePosition`, `DiffSpanHighlight`, and `scroll_to_line` APIs. Context
  lines target the modified side; deletions target the original side.
- Verification: targeted diff tests (3), full `cobdeck-v1` tests (106), format
  check, and strict clippy all passed. A second real-window process did not
  start because an existing `cobdeck-v1` binary was running; automated UI
  behavior remains to be checked in the review/manual pass.

## Plan Change Log

## Review Triage Log

| Finding | Verdict | Route | Evidence / action |
|---|---|---|---|
| Split-mode context lines only highlighted the modified side | medium | patch | Verified in `diff_find_matches`: context rows emitted one `Modified` position even though KIT renders the same source line in both split columns. Context matches now carry an `Original` counterpart and emit two span highlights while remaining one navigable match. |
| Opening each diff appended another global `Ctrl+F` binding | medium | patch | Verified against GPUI Fast's append-only keymap. The binding moved from `DiffPane::new` to the one-time `DeckApp::bind_keys` registration. |
| `Unified` and `Split` bypassed localization | low | patch | Confirmed the labels were string literals. Both now use `tr(...)` with bilingual catalog entries. |

## Design Notes

The editor should make the native capability reachable rather than recreate
scrolling: disabling soft wrap activates KIT's existing horizontal scrollbar,
wheel handling, caret reveal, and selection auto-scroll. The toggle defaults to
unwrapped to satisfy this request while keeping a one-click route back.

For Diff, parse only patch body markers to derive search locations:

- ` ` context targets the modified side at the current new-line number.
- `+` targets the modified side; `-` targets the original side.
- hunk headers reset consecutive old/new line counters.

This keeps search independent of private KIT document internals. Use the
public `DiffLinePosition` and byte spans with `DiffSpanHighlight`, then use
`scroll_to_line` for quick jumps. A compact toolbar owns presentation while
`DiffState` remains authoritative for mode, folding, selection, and scrolling.

## Verification

**Commands:**

- `cargo fmt --all -- --check` -- expected: no formatting changes.
- `cargo test -p cobdeck-v1 diff_` -- expected: diff find-model tests pass.
- `cargo test -p cobdeck-v1` -- expected: all 1.0 shell tests pass.
- `cargo clippy -p cobdeck-v1 --no-deps -- -D warnings` -- expected: no warnings.

**Manual checks (if no CLI):**

- Open a long unwrapped file and confirm horizontal scrollbar/wheel movement;
  toggle wrap and confirm text/selection do not change.
- Open a multi-hunk diff and check Unified/Split, up/down, Ctrl+F, query
  highlights, match count, Enter/Shift+Enter, and wrapped jumps.
