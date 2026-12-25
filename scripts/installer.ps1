# Build the CobDeck Windows installer with Inno Setup.
#
#   .\scripts\installer.ps1                 # package target\release\cobdeck.exe
#   .\scripts\installer.ps1 -Build          # release-build first, then package
#   .\scripts\installer.ps1 -Sign           # sign the exe and the setup
#   .\scripts\installer.ps1 -Sign -SelfSigned # development certificate
#
# Output: target\dist\CobDeck-Setup-<version>-x64.exe
#
# Inno Setup is not vendored; the script looks for ISCC.exe in the usual
# install directories and in the Uninstall registry keys (a per-user or
# portable install can live anywhere), and accepts -Iscc <path>.
param(
    [switch]$Build,
    [switch]$Sign,
    [switch]$SelfSigned,
    [string]$Iscc = '',
    [string]$Version = '',
    [string]$ServerAssetsDir = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $ServerAssetsDir) {
    $ServerAssetsDir = Join-Path $root 'apps\desktop\resources\server'
}
& (Join-Path $PSScriptRoot 'verify-server-assets.ps1') $ServerAssetsDir
$ServerAssetsDir = (Resolve-Path -LiteralPath $ServerAssetsDir).Path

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

# Cargo accepts pre-release versions ("0.2.0-rc.1"), but Inno Setup's
# VersionInfoVersion only takes numeric fields. The display version keeps the
# suffix; the version resource gets the numeric part.
$numericVersion = ($Version -split '[-+]')[0]
if ($numericVersion -notmatch '^\d+(\.\d+){0,3}$') {
    throw "no numeric x.y.z part in version '$Version' for Inno Setup's VersionInfoVersion; pass -Version"
}

if ($Build) {
    & (Join-Path $PSScriptRoot 'build.ps1') -Release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Sign) {
    $signArgs = @{ Path = (Join-Path $root 'target\release\cobdeck.exe') }
    if ($SelfSigned) { $signArgs.SelfSigned = $true }
    & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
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
}
if (-not $Iscc) {
    # Inno Setup lets the user pick any install directory, so the Uninstall
    # registry keys are the only reliable source: %LOCALAPPDATA%\Programs,
    # D:\Tools\..., scoop/winget and chocolatey layouts all qualify.
    $hives = @(
        'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
        'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
    )
    $installs = foreach ($hive in $hives) {
        Get-ChildItem $hive -ErrorAction SilentlyContinue | ForEach-Object {
            $entry = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
            if ($entry.DisplayName -like 'Inno Setup*' -and $entry.InstallLocation) {
                [pscustomobject]@{
                    Version = [string]$entry.DisplayVersion
                    Iscc    = Join-Path $entry.InstallLocation 'ISCC.exe'
                }
            }
        }
    }
    $Iscc = $installs |
        Sort-Object -Property { $_.Version -replace '[^0-9.].*$', '' } -Descending |
        ForEach-Object { $_.Iscc } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1
}
if (-not $Iscc) {
    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($command) { $Iscc = $command.Source }
}
if (-not $Iscc -or -not (Test-Path $Iscc)) {
    throw 'ISCC.exe (Inno Setup) was not found; install Inno Setup 6/7 or pass -Iscc <path>'
}

$outDir = Join-Path $root 'target\dist'
New-Item -ItemType Directory -Force $outDir | Out-Null

Write-Host "Inno Setup: $Iscc"
Write-Host "version: $Version"
& $Iscc "/DServerAssetsDir=$ServerAssetsDir" "/DAppVersion=$Version" "/DAppNumericVersion=$numericVersion" $iss
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$setup = Join-Path $outDir ("CobDeck-Setup-" + $Version + "-x64.exe")
if (-not (Test-Path $setup)) { throw "ISCC reported success but $setup is missing" }

# Sign the setup too: signing only the inner exe leaves the file the user
# actually downloads unsigned.
if ($Sign) {
    $signArgs = @{ Path = $setup }
    if ($SelfSigned) { $signArgs.SelfSigned = $true }
    & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$sizeMb = [math]::Round((Get-Item $setup).Length / 1MB, 1)
Write-Host ("installer: {0} ({1} MB)" -f $setup, $sizeMb)
exit 0
