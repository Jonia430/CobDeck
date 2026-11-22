# Vendored ConPTY runtime

`1.25.261109001/x64/` is the official Microsoft ConPTY runtime from the
`Microsoft.Windows.Console.ConPTY` NuGet package (the `OpenConsole` build used
by Windows Terminal):

- source: <https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY/1.25.261109001>
- package: `microsoft.windows.console.conpty.1.25.261109001.nupkg`
- SHA-256 of the package: `3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09`
  (recompute with `Get-FileHash` when upgrading; the per-file checksums in
  `SHA256SUMS` are authoritative)
- license: MIT, © Microsoft Corporation (see `LICENSE` in this directory)
- both files carry a valid Authenticode signature by
  `CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US`

Contents kept here:

- `conpty.dll` — `CreatePseudoConsole` / `ResizePseudoConsole` /
  `ClosePseudoConsole` plus the VT renderer that drives the host terminal.
- `OpenConsole.exe` — the console host `conpty.dll` launches for every
  pseudoconsole.

## Why it is vendored

`portable-pty` prefers a `conpty.dll` next to the executable over the inbox
`CreatePseudoConsole` in kernel32. The two differ in a way that matters for the
IME: the inbox host (conhost.exe) **does not report cursor moves made while the
program has hidden the cursor**, while the OpenConsole build forwards them.

Agent TUIs (Claude Code, Codex, …) paint their own caret and hide the real
terminal cursor, then move it to the input caret. With the inbox host the
terminal never learns that position, so its IME composition is anchored at the
end of the last painted row; with this runtime the position arrives and the
composition follows the input caret. Measured with a byte-level `portable-pty`
probe (`hide cursor → move cursor`): inbox emits `ESC[?25l` with no following
`CUPS`, OpenConsole emits the `CUPS` after the `ESC[?25l`.

## How it is staged

`scripts/env.ps1` exposes `Install-ConPtyRuntime <dir>`; `build.ps1` and
`dev.ps1` copy the two files next to the built `cobdeck.exe`, the portable
package copies them into `target\dist\CobDeck-win64\`, and
`scripts\installer.ps1` (via `installer\cobdeck.iss`) installs them into the
application directory. They are loaded by name relative to the executable, so a
plain `cargo run` (without those scripts) still uses the inbox host.

## Upgrading

Download the new package from nuget.org, verify the Authenticode signature of
both files, replace this directory, recompute `SHA256SUMS`, and run

```powershell
powershell -ExecutionPolicy Bypass -File ./scripts/test.ps1 -Package cob-session
powershell -ExecutionPolicy Bypass -File ./scripts/build.ps1 -Release -Package
```

The `cob-session` tests spawn real ConPTY shells; with the DLLs next to the
test binary they exercise the vendored host.
