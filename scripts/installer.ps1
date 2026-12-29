# Build the CobDeck Windows installer with Inno Setup.
#
#   .\scripts\installer.ps1                  # package target\release\cobdeck.exe
#   .\scripts\installer.ps1 -Build           # release-build first, then package
#   .\scripts\installer.ps1 -Sign            # sign the exe and the setup
#   .\scripts\installer.ps1 -Sign -SelfSigned # development certificate
#   .\scripts\installer.ps1 -ServerAssetsDir target\server-assets
#
# Output: target\dist\CobDeck-Setup-<version>-x64.exe
#
# Server assets are resolved the same way as build.ps1 -Package: an explicit
# -ServerAssetsDir, then apps\desktop\resources\server, then
# target\server-assets. Present targets are verified and installed into
# {app}\server\<target>\cobdeck-server; missing targets produce a warning.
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
. (Join-Path $PSScriptRoot 'release-common.ps1')
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$iss = Join-Path $root 'installer\cobdeck.iss'
if (-not (Test-Path -LiteralPath $iss -PathType Leaf)) {
    throw "installer script not found: $iss"
}

if (-not $Version) {
    $Version = Get-CobDeckVersion $root
}

# Cargo accepts pre-release versions ("0.2.0-rc.1"), but Inno Setup's
# VersionInfoVersion only takes numeric fields. The display version keeps the
# suffix; the version resource gets the numeric part.
$numericVersion = ($Version -split '[-+]')[0]
if ($numericVersion -notmatch '^\d+(\.\d+){0,3}$') {
    throw "no numeric x.y.z part in version '$Version' for Inno Setup's VersionInfoVersion; pass -Version"
}

$serverAssets = Get-CobDeckServerAssetSet -Root $root -ServerAssetsDir $ServerAssetsDir

if ($Build) {
    & (Join-Path $PSScriptRoot 'build.ps1') -Release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$targetDir = Get-CobDeckTargetDirectory $root
$releaseDir = Join-Path $targetDir 'release'
$exe = Join-Path $releaseDir 'cobdeck.exe'
$localServer = Join-Path $releaseDir 'cobdeck-server.exe'
$localVersion = Get-CobDeckVersion $root
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "target\release\cobdeck.exe is missing; run .\scripts\build.ps1 -Release first (or pass -Build)"
}

if (-not (Test-Path -LiteralPath $localServer -PathType Leaf)) {
    throw "Missing $localServer. Run scripts\build.ps1 -Release first."
}

if ($Sign) {
    foreach ($program in @($exe, $localServer)) {
        $signArgs = @{ Path = $program }
        if ($SelfSigned) { $signArgs.SelfSigned = $true }
        & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
}

$localDir = Install-CobDeckLocalServer -Root $root -Binary $localServer -Dist (Join-Path $targetDir 'installer-assets')

function Find-InnoSetupCompiler([string]$Explicit) {
    if ($Explicit) {
        if (-not (Test-Path -LiteralPath $Explicit -PathType Leaf)) {
            throw "ISCC.exe not found at -Iscc path: $Explicit"
        }
        return (Resolve-Path -LiteralPath $Explicit).Path
    }

    $candidates = @(
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
        'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        'C:\Program Files\Inno Setup 6\ISCC.exe',
        'C:\Program Files (x86)\Inno Setup 7\ISCC.exe',
        'C:\Program Files\Inno Setup 7\ISCC.exe'
    )
    $found = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if ($found) { return $found }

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
    $found = $installs |
        Sort-Object -Property @{
            Expression = {
                $match = [regex]::Match([string]$_.Version, '\d+(\.\d+)*')
                if ($match.Success) {
                    try { [version]$match.Value } catch { [version]'0.0' }
                } else {
                    [version]'0.0'
                }
            }
        } -Descending |
        ForEach-Object { $_.Iscc } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
        Select-Object -First 1
    if ($found) { return $found }

    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    return $null
}

if (-not $Iscc) { $Iscc = Find-InnoSetupCompiler '' }
else { $Iscc = Find-InnoSetupCompiler $Iscc }
if (-not $Iscc -or -not (Test-Path -LiteralPath $Iscc -PathType Leaf)) {
    throw 'ISCC.exe (Inno Setup) was not found; install Inno Setup 6/7 or pass -Iscc <path>'
}

$outDir = Join-Path $targetDir 'dist'
New-Item -ItemType Directory -Force $outDir | Out-Null

$bundledServerTargets = $serverAssets.Targets -join ', '
Write-Host "Inno Setup: $Iscc"
Write-Host "version: $Version"
Write-Host "server assets: $bundledServerTargets"
& $Iscc "/O$outDir" "/DReleaseDir=$releaseDir" "/DLocalServerDir=$localDir" "/DLocalVersion=$localVersion" "/DServerAssetsDir=$($serverAssets.Root)" "/DAppVersion=$Version" "/DAppNumericVersion=$numericVersion" $iss
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$setup = Join-Path $outDir ("CobDeck-Setup-" + $Version + "-x64.exe")
if (-not (Test-Path -LiteralPath $setup -PathType Leaf)) {
    throw "ISCC reported success but $setup is missing"
}

# Sign the setup too: signing only the inner exe leaves the file the user
# actually downloads unsigned.
if ($Sign) {
    $signArgs = @{ Path = $setup }
    if ($SelfSigned) { $signArgs.SelfSigned = $true }
    & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$sizeMb = [math]::Round((Get-Item -LiteralPath $setup).Length / 1MB, 1)
Write-Host ("installer: {0} ({1} MB)" -f $setup, $sizeMb)
exit 0
