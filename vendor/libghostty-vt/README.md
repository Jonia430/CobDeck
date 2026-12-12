# Vendored libghostty-vt

`1.0.1/x86_64-windows-gnu/` is the official prebuilt package from

- source: <https://release.files.ghostty.org/libghostty-vt/1.0.1/ghostty-vt-1.0.1-x86_64-windows-gnu.zip>
- SHA-256 of the zip: `8e2eb9e1822e85d786b456c8beb86f49d09c318c91f0c2913f91e7ffa12cda29`
- license: MIT (see `LICENSE` in the same directory)

Contents kept here:

- `include/` — the 1.0.1 C headers the hand-written bindings in
  `crates/cob-term-core/src/ghostty/sys.rs` are transcribed from.
- `lib/ghostty-vt-static.lib` — the static archive used by the Windows GNU
  build (`feature = "vt-ghostty"`). `crates/cob-term-core/build.rs` stages a
  hard link as `libghostty-vt-static.a` because rustc's rlib metadata check
  only finds GNU-named archives.
- `lib/ghostty-vt.lib` — the import library for a DLL build. Not used yet;
  the MSVC path needs `bin/ghostty-vt.dll` alongside the executable.

`SHA256SUMS` pins every file. To upgrade: download the new package, verify the
zip checksum, replace this directory, then run

```powershell
powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1 -Package cob-term-core
```

and the `vt-ghostty` test run. A minor-version change can add trailing fields to
fixed-size structs; `sys::assert_layouts()` and the parse of the remaining
structs must be re-checked against the new headers before the archive is kept.

Other targets (Linux/macOS) need a Zig-built library; point
`COBDECK_GHOSTTY_LIB_DIR` at its directory. Only the Windows GNU static link is
vendored.
