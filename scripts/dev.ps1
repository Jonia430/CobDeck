# Fast local loop for CobDeck: compile what changed, then launch.
#
#   .\scripts\dev.ps1              # debug build of changed crates, then run
#   .\scripts\dev.ps1 -NoBuild     # relaunch the last binary immediately
#   .\scripts\dev.ps1 -Release     # release binary
#   .\scripts\dev.ps1 -Watch       # rebuild + relaunch on every save
#   .\scripts\dev.ps1 -Alacritty   # old alacritty_terminal kernel
#
# On feat/1.0-gpui-kit this builds apps/desktop-v1 (Cargo package
# cobdeck-v1), while keeping the historical script names and switches.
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

if ($Ghostty -and $Alacritty) {
    throw '-Ghostty and -Alacritty are mutually exclusive; libghostty-vt is the default.'
}
$env:COBDECK_TERM_BACKEND = if ($Alacritty) { 'alacritty' } else { 'ghostty' }
if (-not $Alacritty) { Assert-GhosttyCargoDefault }

$profileName = if ($Release) { 'release' } else { 'debug' }
$exe = Join-Path $root "target\$profileName\cobdeck-v1.exe"

# Development runs use `.cobdeck` beside target\<profile>\cobdeck-v1.exe, the
# shared portable layout used by 0.1 and 0.2. An explicit
# COBDECK_V1_STATE_DIR or COBDECK_STATE_DIR still wins.
$stateLabel = if ($env:COBDECK_V1_STATE_DIR) {
    $env:COBDECK_V1_STATE_DIR
} elseif ($env:COBDECK_STATE_DIR) {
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

$cargoArgs = @('run', '-p', 'cobdeck-v1', '--bin', 'cobdeck-v1')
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
