# Windows GNU server regression suite. Run in a fresh PowerShell process.
$ErrorActionPreference = 'Stop'
$shim = Join-Path $PSScriptRoot '..\target\tools\fxc.exe'
if (-not $env:GPUI_FXC_PATH -and (Test-Path $shim) -and -not (Get-Command Get-FileHash -ErrorAction SilentlyContinue)) {
    $env:GPUI_FXC_PATH = (Resolve-Path $shim).Path
}
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root
$env:TEMP = $env:TMP = $env:TMPDIR = (New-Item -ItemType Directory -Force -Path "target/server-test-$PID").FullName

# Git itself can run even when its shell cannot start hooks or filters.
& git -c 'alias.cobdeck-shell-check=!echo Git shell ready' cobdeck-shell-check
if ($LASTEXITCODE -ne 0) {
    throw 'Git could not launch its shell. Check Git for Windows and MSYS permissions before running server tests.'
}
& git lfs version
if ($LASTEXITCODE -ne 0) {
    throw 'Install Git LFS to run the full server compatibility suite.'
}
& cargo test -p cobdeck-server -p cob-server-core -p cob-server-protocol --no-fail-fast -- --test-threads=3
exit $LASTEXITCODE
