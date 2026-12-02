# Fast local loop for the gpui-kit 1.0 UI demo.
#
#   .\scripts\kit-dev.ps1              # incremental build, then launch
#   .\scripts\kit-dev.ps1 -BuildOnly   # compile without launching
#   .\scripts\kit-dev.ps1 -NoBuild     # relaunch the last binary
#   .\scripts\kit-dev.ps1 -Release     # build and launch the release binary
#   .\scripts\kit-dev.ps1 -Watch       # rebuild and relaunch on every save
#
# BuildOnly and Watch also support -Release. Watch needs cargo-watch:
#   cargo install cargo-watch

param(
    [switch]$Release,
    [switch]$NoBuild,
    [switch]$Watch,
    [switch]$BuildOnly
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
$exe = Join-Path $root "target\$profileName\cobdeck-kit-demo.exe"

if ($NoBuild) {
    if (-not (Test-Path $exe)) {
        throw "no binary at $exe. Run .\scripts\kit-dev.ps1 once without -NoBuild."
    }
    Write-Host "launching $exe"
    Start-Process -FilePath $exe -WorkingDirectory $root
    exit 0
}

$cargoArgs = @($(if ($BuildOnly) { 'build' } else { 'run' }), '-p', 'cobdeck-kit-demo')
if ($Release) {
    $cargoArgs += '--release'
}

if ($Watch) {
    if (-not (Get-Command cargo-watch -ErrorAction SilentlyContinue)) {
        throw 'cargo-watch is not installed. Run: cargo install cargo-watch'
    }
    & cargo watch -x ($cargoArgs -join ' ')
    exit $LASTEXITCODE
}

& cargo @cargoArgs
exit $LASTEXITCODE
