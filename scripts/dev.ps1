# Fast local loop for CobDeck: compile what changed, then launch.
#
#   .\scripts\dev.ps1              # debug build of changed crates, then run
#   .\scripts\dev.ps1 -NoBuild     # relaunch the last binary immediately
#   .\scripts\dev.ps1 -Release     # release binary
#   .\scripts\dev.ps1 -Watch       # rebuild + relaunch on every save
#   .\scripts\dev.ps1 -Alacritty   # old alacritty_terminal kernel
#
# Rust is compiled ahead of time, so a source change always needs a rebuild —
# there is no interpreter or hot-reload mode (GPUI 0.2 cannot swap code into a
# running window). What keeps the loop short is that `cargo run` only
# recompiles the crates that changed and relinks: touching a file under
# `apps/desktop` normally means one crate plus the link, not a full build.
#
# `-Watch` needs cargo-watch: `cargo install cargo-watch`.

param(
    [switch]$Release,
    [switch]$NoBuild,
    [switch]$Watch,
    [switch]$Ghostty,
    [switch]$Alacritty
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

$exe = Join-Path $root $(if ($Release) { 'target\release\cobdeck.exe' } else { 'target\debug\cobdeck.exe' })

# Keep the vendored ConPTY runtime beside the binary `cargo run` launches;
# portable-pty only prefers it when it sits next to the executable.
Install-ConPtyRuntime (Split-Path $exe)

if ($NoBuild) {
    if (-not (Test-Path $exe)) {
        throw "no binary at $exe. Run .\scripts\dev.ps1 once without -NoBuild."
    }
    Write-Host "launching $exe"
    # Start-Process detaches, so the console comes back while the window runs.
    Start-Process -FilePath $exe -WorkingDirectory $root
    exit 0
}

if ($Ghostty -and $Alacritty) {
    throw '-Ghostty and -Alacritty are mutually exclusive; the Ghostty kernel is already the default.'
}
$cargoArgs = @('run', '-p', 'cobdeck', '--bin', 'cobdeck')
if ($Release) { $cargoArgs += '--release' }
if ($Alacritty) { $cargoArgs += '--no-default-features' }

if ($Watch) {
    if (-not (Get-Command cargo-watch -ErrorAction SilentlyContinue)) {
        throw "cargo-watch is not installed. Run: cargo install cargo-watch"
    }
    & cargo watch -x ($cargoArgs -join ' ')
    exit $LASTEXITCODE
}

& cargo @cargoArgs
exit $LASTEXITCODE
