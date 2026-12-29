# Fast local loop for CobDeck: compile what changed, then launch.
#
#   .\scripts\dev.ps1              # debug build of changed crates, then run
#   .\scripts\dev.ps1 -NoBuild     # relaunch the last binary immediately
#   .\scripts\dev.ps1 -Release     # release binary
#   .\scripts\dev.ps1 -Watch       # rebuild + relaunch on every save
#
# This builds apps/desktop (Cargo package cobdeck).
#
# `-Watch` needs cargo-watch: `cargo install cargo-watch`.

param(
    [switch]$Release,
    [switch]$NoBuild,
    [switch]$Watch
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

$profileName = if ($Release) { 'release' } else { 'debug' }
$exe = Join-Path $root "target\$profileName\cobdeck.exe"

# Development runs use `.cobdeck` beside target\<profile>\cobdeck.exe.
# An explicit COBDECK_STATE_DIR still wins.
$stateLabel = if ($env:COBDECK_STATE_DIR) {
    $env:COBDECK_STATE_DIR
} else {
    Join-Path (Split-Path $exe) '.cobdeck'
}

# Keep the vendored ConPTY runtime beside the binary `cargo run` launches;
# portable-pty only prefers it when it sits next to the executable.
Install-ConPtyRuntime (Split-Path $exe)

if ($NoBuild) {
    if (-not (Test-Path $exe)) {
        throw "no binary at $exe. Run .\scripts\dev.ps1 once without -NoBuild."
    }
    Write-Host "launching $exe (state: $stateLabel)"
    Start-Process -FilePath $exe -WorkingDirectory $root
    exit 0
}

# Keep Linux assets in sync without leaking target-specific CC or Ghostty into Cargo.
if (-not $env:COBDECK_SERVER_ASSETS_DIR) {
    & (Get-Process -Id $PID).Path -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'dev-server.ps1') -ProfileName $profileName
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
}

$cargoArgs = @('run', '-p', 'cobdeck', '--bin', 'cobdeck')
if ($Release) { $cargoArgs += '--release' }

if ($Watch) {
    if (-not (Get-Command cargo-watch -ErrorAction SilentlyContinue)) {
        throw "cargo-watch is not installed. Run: cargo install cargo-watch"
    }
    & cargo watch -x ($cargoArgs -join ' ')
    exit $LASTEXITCODE
}

Write-Host "state: $stateLabel"
& cargo @cargoArgs
exit $LASTEXITCODE
