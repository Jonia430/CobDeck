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
