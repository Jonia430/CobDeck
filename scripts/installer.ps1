# Build the CobDeck Windows installer with Inno Setup.
#
#   .\scripts\installer.ps1                 # package target\release\cobdeck.exe
#   .\scripts\installer.ps1 -Build          # release-build first, then package
#   .\scripts\installer.ps1 -Sign           # sign the exe before packaging
#
# Output: target\dist\CobDeck-Setup-<version>-x64.exe
#
# Inno Setup is not vendored; the script looks for ISCC.exe in the usual
# install directories and accepts -Iscc <path> for a portable install.
param(
    [switch]$Build,
    [switch]$Sign,
    [string]$Iscc = '',
    [string]$Version = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$iss = Join-Path $root 'installer\cobdeck.iss'
if (-not (Test-Path $iss)) { throw "installer script not found: $iss" }

if (-not $Version) {
    $cargo = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    $match = [regex]::Match($cargo, '(?m)^\[workspace\.package\]([\s\S]*?)(?=^\[|\z)')
    if ($match.Success) {
        $versionMatch = [regex]::Match($match.Groups[1].Value, '(?m)^\s*version\s*=\s*"([^"]+)"')
        if ($versionMatch.Success) { $Version = $versionMatch.Groups[1].Value }
    }
}
if (-not $Version) { throw 'cannot read the workspace version from Cargo.toml; pass -Version' }

if ($Build) {
    & (Join-Path $PSScriptRoot 'build.ps1') -Release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Sign) {
    & (Join-Path $PSScriptRoot 'sign.ps1') -Path (Join-Path $root 'target\release\cobdeck.exe')
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$exe = Join-Path $root 'target\release\cobdeck.exe'
if (-not (Test-Path $exe)) {
    throw "target\release\cobdeck.exe is missing; run .\scripts\build.ps1 -Release first"
}

if (-not $Iscc) {
    $candidates = @(
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
        'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        'C:\Program Files\Inno Setup 6\ISCC.exe',
        'C:\Program Files (x86)\Inno Setup 7\ISCC.exe',
        'C:\Program Files\Inno Setup 7\ISCC.exe'
    )
    $Iscc = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $Iscc) {
        $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
        if ($command) { $Iscc = $command.Source }
    }
}
if (-not $Iscc -or -not (Test-Path $Iscc)) {
    throw 'ISCC.exe (Inno Setup) was not found; install Inno Setup 6/7 or pass -Iscc <path>'
}

$outDir = Join-Path $root 'target\dist'
New-Item -ItemType Directory -Force $outDir | Out-Null

Write-Host "Inno Setup: $Iscc"
Write-Host "version: $Version"
& $Iscc "/DAppVersion=$Version" $iss
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$setup = Join-Path $outDir ("CobDeck-Setup-" + $Version + "-x64.exe")
if (-not (Test-Path $setup)) { throw "ISCC reported success but $setup is missing" }
Write-Host ("installer: " + $setup)
exit 0
