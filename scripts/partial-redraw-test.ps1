# Launch CobDeck with repeatable partial-redraw diagnostics.
#
#   .\scripts\partial-redraw-test.ps1 -PartialRedraw off
#   .\scripts\partial-redraw-test.ps1 -PartialRedraw on -NoBuild
#   .\scripts\partial-redraw-test.ps1 -PartialRedraw off -ForceSoftware
#   .\scripts\partial-redraw-test.ps1 -PartialRedraw off -FrameTrace
#   .\scripts\partial-redraw-test.ps1 -PartialRedraw off -DryRun
#
# GPUI_PARTIAL_REDRAW is applied only to the launched process. The caller's
# environment is restored immediately after launch. The app writes diagnostics
# to cobdeck.log in its state directory.

param(
    [ValidateSet('auto', 'on', 'off')]
    [string]$PartialRedraw = 'off',
    [switch]$Release,
    [switch]$NoBuild,
    [switch]$ForceSoftware,
    [switch]$FrameTrace,
    [string]$StateDir = '',
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

$profileName = if ($Release) { 'release' } else { 'debug' }
$cargoArgs = @('build', '-p', 'cobdeck', '--bin', 'cobdeck')
if ($Release) { $cargoArgs += '--release' }
$exe = Join-Path $root "target\$profileName\cobdeck.exe"

if (-not $NoBuild -and -not $DryRun) {
    Write-Host "building $profileName CobDeck"
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
}

if (-not (Test-Path $exe) -and -not $DryRun) {
    throw "no binary at $exe. Run without -NoBuild first."
}

function Resolve-FromRoot([string]$Path) {
    if ([System.IO.Path]::IsPathRooted($Path)) {
        return [System.IO.Path]::GetFullPath($Path)
    }
    return [System.IO.Path]::GetFullPath((Join-Path $root $Path))
}

$stateDir = if ($StateDir) {
    Resolve-FromRoot $StateDir
} elseif ($env:COBDECK_STATE_DIR) {
    Resolve-FromRoot $env:COBDECK_STATE_DIR
} else {
    Join-Path (Split-Path $exe) '.cobdeck'
}
$logPath = Join-Path $stateDir 'cobdeck.log'

$partialValue = switch ($PartialRedraw) {
    'on' { '1' }
    'off' { '0' }
    default { $null }
}

$names = @(
    'GPUI_PARTIAL_REDRAW',
    'COBDECK_FORCE_SOFTWARE',
    'COBDECK_FRAME_BUDGET',
    'COBDECK_FRAME_TRACE',
    'COBDECK_STATE_DIR',
    'RUST_LOG'
)
$previous = @{}
foreach ($name in $names) {
    $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}

function Set-ProcessSetting([string]$Name, [string]$Value) {
    if ($null -eq $Value) {
        Remove-Item -Path "Env:$Name" -ErrorAction SilentlyContinue
    } else {
        Set-Item -Path "Env:$Name" -Value $Value
    }
}

try {
    Set-ProcessSetting 'GPUI_PARTIAL_REDRAW' $partialValue
    Set-ProcessSetting 'COBDECK_FORCE_SOFTWARE' $(if ($ForceSoftware) { '1' } else { $null })
    Set-ProcessSetting 'COBDECK_FRAME_BUDGET' '1'
    Set-ProcessSetting 'COBDECK_FRAME_TRACE' $(if ($FrameTrace) { '1' } else { $null })
    Set-ProcessSetting 'COBDECK_STATE_DIR' $stateDir
    Set-ProcessSetting 'RUST_LOG' 'cobdeck=debug,cob_term_gpui=debug'

    Write-Host "partial redraw: $PartialRedraw ($(if ($partialValue) { $partialValue } else { 'adapter default' }))"
    Write-Host "force software: $ForceSoftware"
    Write-Host "frame trace:    $FrameTrace"
    Write-Host "state:          $stateDir"
    Write-Host "log:            $logPath"

    if ($DryRun) {
        Write-Host 'dry run: application not launched'
        exit 0
    }

    Install-ConPtyRuntime (Split-Path $exe)
    $process = Start-Process -FilePath $exe -WorkingDirectory $root -PassThru
    Write-Host "launched pid=$($process.Id)"
    Write-Host "after reproducing the slow scroll, close the window and inspect: $logPath"
} finally {
    foreach ($name in $names) {
        Set-ProcessSetting $name $previous[$name]
    }
}
