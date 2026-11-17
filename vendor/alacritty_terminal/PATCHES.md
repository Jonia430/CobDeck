# CobDeck fork of `alacritty_terminal`

Upstream: `alacritty_terminal 0.26.0` (crates.io). This directory is the
unmodified upstream source plus the delta below. `Cargo.toml`,
`LICENSE-APACHE` and `README.md` are upstream; `[workspace]` was added so the
crate is not picked up as a member of the CobDeck workspace, and the `[[test]]
ref` target was dropped because upstream's `tests/` directory is not vendored.

## Delta: keep a wrapped line that crosses the viewport top visible

- `src/grid/mod.rs`, `src/grid/row.rs`, `src/term/cell.rs`
  - add `GridCell::is_blank_for_resize` (default: `is_empty`), implemented for
    `Cell` like `is_empty` but ignoring a stale `WRAPLINE` flag, and
    `Row::is_blank_for_resize`.
- `src/grid/resize.rs`
  - call `reveal_wrapped_top_line()` after the column-shrink reflow rebuilds
    the raw storage;
  - add `Grid::reveal_wrapped_top_line()`: when the live viewport starts in
    the middle of a wrapped logical line and the bottom of the viewport has
    blank rows, move the viewport start back by `min(hidden, clear_tail)` rows,
    rotate and shorten storage by the same amount (the revealed rows leave
    scrollback, the blank rows are consumed), and move the cursors with the
    content. Refuse the repair if it would clamp the primary cursor onto a
    different row.

The rest of `src/` is byte-identical to 0.26.0.

## Reapplying on upgrade

1. Copy the new crates.io source over this directory (keep `PATCHES.md`).
2. Re-add `[workspace]` to `Cargo.toml` and drop the upstream `[[test]]`
   target whose file is not vendored.
3. Re-apply the delta above. The only upstream code the patch depends on is
   `Storage::rotate`/`Storage::shrink_lines`, `Grid::history_size`, and the
   `WRAPLINE` flag; if those changed, re-check the ring math: after
   `replace_inner` the window is exactly `len` rows, and rotate must always be
   paired with `shrink_lines` or the blank rows rotate into the oldest
   scrollback.
4. Run the verification tests below.

## Verification

The fork is a `[patch.crates-io]` dependency, not a workspace member, so its
code is exercised through `cob-term` (which uses the real `Cell`/`Grid`):

```bash
cargo test -p cob-term shrinking_keeps_the_current_prompt_start_visible
cargo test -p cob-term reveal_does_not_insert_blank_scrollback_lines
cargo test -p cob-term reveal_refuses_to_clamp_the_cursor_onto_text
cargo test -p cob-term settle_repairs_after_the_repaint_quiet_window
cargo test -p cob-term
```

Upstream's own unit tests can be run directly with
`cargo test --manifest-path vendor/alacritty_terminal/Cargo.toml`; they are not
part of `cargo test --workspace`.

## Upstream status

The change is CobDeck-local; no upstream issue or pull request is linked yet.
Remove the fork (and the `[patch.crates-io]` entry in the root `Cargo.toml`)
once upstream exposes the same anchoring behaviour.
