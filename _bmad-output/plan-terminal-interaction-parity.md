---
title: 'Align 1.0 terminal shortcuts and mouse behavior with 0.1'
type: feature
ticket: ''
created: '2026-12-08'
status: built
baseline_revision: '43ff2c5cae54b0129822408afeb7df9516fcff73'
route: 'full'
route_source: 'auto'
risk: 'high'
review: 'quick'
review_source: 'pinned'
lenses_ran: [quick]
review_loop_iteration: 0
context:
  - 'docs/1.0-REFACTOR.md'
  - 'apps/desktop-v1/README.md'
---

<frozen-after-approval reason="human-owned intent - do not modify unless human renegotiates">

## Intent

**Problem:** The 1.0 terminal does not expose the 0.1 configurable shortcut
table or full selection/right-click/middle-click settings. It also lets the
Root-level Tab binding move UI focus instead of completing in the shell, and it
has no 0.1 history suggestion for Right to accept.

**Approach:** Add persisted terminal shortcuts and mouse policies, give focused
terminals their own Tab binding, and port the 0.1 input-line/history suggestion
so Right accepts only the visible command completion.

## Boundaries & Constraints

**Always:** Programs using terminal mouse reporting receive right and middle
button events unchanged. Shortcut edits apply to open terminals without a
restart. Existing 1.0 preferences remain readable. A focused terminal owns Tab
and Right before window focus navigation.

**Never:** Change PTY ownership, frame rendering, shell command execution, FILES
clipboard behavior, or unrelated global shortcuts. Do not overwrite the current
uncommitted pane workspace-quick-open work.

## I/O & Edge-Case Matrix

| ID | Scenario | Input / State | Expected Output / Behavior | Error Handling |
|----|----------|--------------|---------------------------|----------------|
| SC-1 | Default shell editing | Focused shell, Ctrl+A or Ctrl+U | The configured control byte reaches the shell | No UI interception |
| SC-2 | Rebind terminal action | Settings recorder receives a modified key chord | Binding persists and is used by focused panes immediately | Unmodified keys are ignored while recording |
| SC-3 | Copy and clear | Selection released, `CopyAndClear` | Selected text is copied and highlight clears | Empty/single-cell selection is discarded |
| SC-4 | Copy and keep | Selection released, `CopyAndKeep` | Selected text is copied and highlight remains | Empty selection is ignored |
| SC-5 | Keep only | Selection released, `KeepOnly` | Highlight remains and clipboard is untouched | No selection action is performed |
| SC-6 | Right or middle action | Mouse reporting disabled and action is Paste/CopyOrPaste/None | Configured action runs | Empty clipboard is a no-op |
| SC-7 | Show right-click menu | Mouse reporting disabled and right action is ShowMenu | A Copy/Paste menu opens at the press | Menu closes on dismiss |
| SC-8 | Mouse-aware program | Mouse reporting enabled | Original button events are encoded to the program | Local mouse policy is bypassed |
| KB-1 | Shell completion | Focused shell prompt, Tab | Tab byte reaches the shell and completion runs | UI focus does not move |
| KB-2 | History suggestion | A matching prior command is visible as a suffix | Right replaces the current line with that command | Stale or shell-painted prediction is not accepted locally |
| KB-3 | History lifecycle | User submits a command | The line is recorded once and available at the next prompt | Blank/control/multiline input is ignored |

</frozen-after-approval>

## Code Map

- `apps/desktop-v1/Cargo.toml` - add `cob-config` to reuse the 0.1 action enums.
- `apps/desktop-v1/src/prefs.rs` - persist terminal policies and shortcut map;
  migrate the old boolean `copy_on_select`; add chord formatting/matching and
  scoped local/SSH history paths.
- `apps/desktop-v1/src/command_history.rs` - port the 0.1 durable shared history
  store; consume the existing `cob-history` model.
- `apps/desktop-v1/src/main.rs`, `apps/desktop-v1/Cargo.toml` - register the
  history module and dependency.
- `apps/desktop-v1/src/terminal_pane.rs` - resolve configured shortcuts,
  execute copy/paste/readline commands, finish selections by policy, run
  non-reporting aux actions, own the small terminal context menu, add a
  `Terminal` key context/action for Tab, and port the 0.1 `InputLine` and
  suggestion lifecycle.
- `apps/desktop-v1/src/app.rs` - add a Terminal settings page and shortcut
  recorder; capture chords at the root while Settings is open and clear state
  when the editor closes.
- `apps/desktop-v1/locales/ui.yml` - English copy for newly visible strings.
- `apps/desktop-v1/README.md`, `docs/1.0-REFACTOR.md` - record the feature and
  its verification boundary.
- Reuse `cob-config::{TerminalSelectionAction, TerminalRightClickAction,
  TerminalMiddleClickAction}`, `cob-history` and existing `cob-term-core` key
  encoding. Reuse `PopupMenu` for ShowMenu rather than creating a second menu
  framework. The 0.1 `TerminalView` is the behavioral reference for history,
  Right acceptance, shell-painted prediction and Tab ownership.
- Do not alter `cob-terminal-ui` selection geometry or `cob-session` clipboard
  transport.

## Tasks & Acceptance

**Execution:**
- [x] `apps/desktop-v1/Cargo.toml`, `apps/desktop-v1/src/prefs.rs` - add and
  normalize terminal policy/shortcut preferences and scoped history paths with
  legacy migration/unit tests.
- [x] `apps/desktop-v1/src/command_history.rs`, `apps/desktop-v1/src/main.rs` -
  port the shared durable history store and register it.
- [x] `apps/desktop-v1/src/terminal_pane.rs` - dispatch configured commands,
  implement selection/aux mouse actions, override Tab with a terminal-scoped
  action, restore history suggestions/Right acceptance/Enter recording, and
  test pure routing.
- [x] `apps/desktop-v1/src/app.rs` - add the Terminal settings page, editable
  shortcut rows, recorder lifecycle and reset action.
- [x] `apps/desktop-v1/locales/ui.yml` - translate every new UI string.
- [x] `apps/desktop-v1/README.md`, `docs/1.0-REFACTOR.md` - document parity and
  verification.

**Acceptance Criteria:**
- SC-1: WHEN a default readline chord is pressed in a focused shell, the system
  shall send the corresponding control byte unless the user reassigned it.
- SC-2: WHEN the user records a terminal shortcut, the system shall persist it
  and apply it to open local and SSH terminals.
- SC-3..SC-5: WHEN a selection gesture ends, the system shall apply the chosen
  copy/keep policy.
- SC-6..SC-8: WHEN an auxiliary button is pressed, the system shall honor local
  policy only when the running program has not requested mouse reporting.
- KB-1: WHEN Tab is pressed in a focused shell, the system shall send it to the
  shell and shall not traverse application focus.
- KB-2: WHEN a valid suggestion is visible, the system shall let Right accept it;
  otherwise Right shall remain the shell's key.
- KB-3: WHEN Enter submits a shell line, the system shall record the confirmed
  line for future suggestions.

## Implementation Notes

- Implemented directly in the main session after the delegated builder returned
  without accepting its task.
- The final matrix audit is covered by the new prefs and terminal tests, plus
  the existing `cob-history` and `cob-term-core` tests run during verification.
- The interactive-desktop real-window pass could not run because this execution
  session exposed no visible `cobdeck-v1` process. CLI verification is complete.

## Plan Change Log

## Review Triage Log

- self-review | patch | Keyboard review found that the Terminal Tab action could
  still send `\t` while the search overlay or a dead SSH session owned input.
  `TerminalPane::on_terminal_tab` now returns before writing in both states;
  the focused terminal tests and full suite pass.
- self-review | patch | Selection review found that `CopyAndClear` cleared a
  multi-cell selection without requesting a repaint. `finish_selection` now
  notifies only when an existing selection was actually removed.

## Design Notes

Defaults preserve the current 1.0 edit chords (`Ctrl+Shift+C` copy and
`Ctrl+Shift+V` paste) while exposing all 0.1 terminal actions. `Ctrl+A/E/U/K/W/R/L/Y`
remain shell controls by default. A shortcut row is intentionally a recorder,
not free-form text, so invalid chord strings cannot disable the shell.

`gpui-base` binds Tab at `Root` to focus traversal. The terminal therefore
needs a child `Terminal` context with `tab` and `shift-tab` actions; forwarding
from those actions keeps the root binding from seeing the key. Right itself
stays unbound: the pane accepts a suggestion only when the line, cursor and
screen state are trustworthy, then forwards Right normally in every other case.

The existing boolean `copy_on_select` maps as follows: `true` becomes
`CopyAndKeep`, `false` becomes `KeepOnly`; a fresh preferences file uses the
0.1 default `CopyAndClear`. Existing mouse-aware programs bypass every local
policy because terminal protocol correctness outranks UI convenience.

## Verification

**Commands:**
- `cargo test -p cobdeck-v1` - expected: all unit tests pass.
- `cargo test -p cob-history` - expected: history model tests pass.
- `cargo check -p cobdeck-v1` - expected: successful build check.
- `cargo fmt --all -- --check` - expected: no formatting diff.
- `cargo clippy -p cobdeck-v1 --no-deps -- -D warnings` - expected: no warnings.
- `cargo test -p cob-term-core control_keys` - expected: control-key encoding remains intact.

**Manual checks (if no CLI):**
- Open Settings > Terminal and verify all three mouse/selection dropdowns and
  terminal shortcut rows are present and editable.
- In a shell, verify Ctrl+A/U behavior, rebind one shortcut, then use the new
  chord without restarting.
- At a prompt, type a directory prefix and press Tab: completion must occur and
  focus must remain in the terminal. Type a prefix of a previously run command:
  verify the suffix is visible and Right accepts it.
