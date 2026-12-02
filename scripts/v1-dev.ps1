# Fast local loop for the CobDeck 1.0 shell (`apps/desktop-v1`).
#
#   .\scripts\v1-dev.ps1               # incremental build, then launch
#   .\scripts\v1-dev.ps1 -BuildOnly    # compile without launching
#   .\scripts\v1-dev.ps1 -NoBuild      # relaunch the last binary
#   .\scripts\v1-dev.ps1 -Release      # build and launch the release binary
#   .\scripts\v1-dev.ps1 -Watch        # rebuild and relaunch on every save
#   .\scripts\v1-dev.ps1 -StateDir D:\tmp\v1   # override the 1.0 state dir
#
# The 1.0 shell never touches the 0.x state. Without -StateDir it writes to
# `target\v1-state` so a development run cannot collide with an installed
# CobDeck. Watch needs cargo-watch: cargo install cargo-watch

param(
    [switch]$Release,
    [switch]$NoBuild,
    [switch]$Watch,
    [switch]$BuildOnly,
    [string]$StateDir = ''
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

if ($NoBuild -and $BuildOnly) {
    throw '-NoBuild and -BuildOnly cannot be used together.'
}
if ($NoBuild -and $Watch) {
    throw '-NoBuild and -Watch cannot be used together.'
}

$profileName = if ($Release) { 'release' } else { 'debug' }
$exe = Join-Path $root "target\$profileName\cobdeck-v1.exe"
$state = if ($StateDir) { $StateDir } else { Join-Path $root 'target\v1-state' }

if ($NoBuild) {
    if (-not (Test-Path $exe)) {
        throw "no binary at $exe. Run .\scripts\v1-dev.ps1 once without -NoBuild."
    }
    $env:COBDECK_V1_STATE_DIR = $state
    Write-Host "launching $exe (state: $state)"
    Start-Process -FilePath $exe -WorkingDirectory $root
    exit 0
}

$cargoArgs = @($(if ($BuildOnly) { 'build' } else { 'run' }), '-p', 'cobdeck-v1')
if ($Release) {
    $cargoArgs += '--release'
}

if ($Watch) {
    if (-not (Get-Command cargo-watch -ErrorAction SilentlyContinue)) {
        throw 'cargo-watch is not installed. Run: cargo install cargo-watch'
    }
    $env:COBDECK_V1_STATE_DIR = $state
    & cargo watch -x ($cargoArgs -join ' ')
    exit $LASTEXITCODE
}

$env:COBDECK_V1_STATE_DIR = $state
& cargo @cargoArgs
exit $LASTEXITCODE
