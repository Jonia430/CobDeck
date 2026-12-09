# Run the workspace tests with the same Windows GNU environment as build.ps1.
#
#   .\scripts\test.ps1                      # default (libghostty-vt) backend
#   .\scripts\test.ps1 -Alacritty           # old alacritty_terminal backend
#   .\scripts\test.ps1 -Package cob-term    # package-scoped default backend
param([string]$Package = '', [switch]$Ghostty, [switch]$Alacritty)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

if ($Ghostty -and $Alacritty) {
    throw '-Ghostty and -Alacritty are mutually exclusive.'
}
$env:COBDECK_TERM_BACKEND = if ($Alacritty) { 'alacritty' } else { 'ghostty' }
if (-not $Alacritty) { Assert-GhosttyCargoDefault }

if ($Package) {
    & cargo test -p $Package
} else {
    & cargo test --workspace
}
$testExit = $LASTEXITCODE

# Kernel crates must never grow a dependency on gpui or the theme model.
& (Join-Path $PSScriptRoot 'check-layers.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

exit $testExit
