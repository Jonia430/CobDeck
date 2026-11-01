# Build CobDeck on Windows with the Rust GNU + MinGW toolchain.
#
#   .\scripts\build.ps1                 # debug build
#   .\scripts\build.ps1 -Release        # release build
#   .\scripts\build.ps1 -Run            # build and launch
#   .\scripts\build.ps1 -Release -Sign  # build, then sign the exe
#
# Set MINGW_PREFIX if your MinGW lives somewhere other than the
# auto-detected locations. The MSVC toolchain works without this script.

param(
    [switch]$Release,
    [switch]$Run,
    [switch]$Sign,
    [switch]$SelfSigned
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

$cargoArgs = @('build', '-p', 'cobdeck')
if ($Release) { $cargoArgs += '--release' }

Write-Host "cargo $($cargoArgs -join ' ')"
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if ($Sign) {
    $exe = if ($Release) { 'target\release\cobdeck.exe' } else { 'target\debug\cobdeck.exe' }
    $signArgs = @{ Path = (Join-Path $root $exe) }
    if ($SelfSigned) { $signArgs.SelfSigned = $true }
    & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Run) {
    # The package also builds `cobdeck-demo`; name the binary explicitly so
    # `cargo run` never has to guess.
    $runArgs = @('run', '-p', 'cobdeck', '--bin', 'cobdeck')
    if ($Release) { $runArgs += '--release' }
    & cargo @runArgs
}
