# Run the workspace tests with the same Windows GNU environment as build.ps1.
#
#   .\scripts\test.ps1                      # workspace tests
#   .\scripts\test.ps1 -Package cob-term-core    # one package
param([string]$Package = '')

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

if (-not $Package -or $Package -eq 'cobdeck') {
    # Desktop fixtures exercise the real IPC server, also in a desktop-only run.
    & cargo build -p cobdeck-server --bin cobdeck-server
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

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
