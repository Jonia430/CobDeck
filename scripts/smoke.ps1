# Real-window smoke test for the CobDeck 1.0 desktop shell.
#
#   .\scripts\smoke.ps1
#   .\scripts\smoke.ps1 -NoBuild
#   .\scripts\smoke.ps1 -KeepState
#
# The script builds `target\release\cobdeck.exe`, launches it with an
# isolated state directory, opens and closes the command palette through
# scripts\ui.ps1, captures screenshots, and fails on a panic or an unexpected
# process exit.
param(
    [switch]$NoBuild,
    [switch]$KeepState,
    [int]$SettleMs = 1500
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$work = Join-Path $root 'target\v1-smoke'
$shots = Join-Path $work 'shots'
$state = Join-Path $work 'state'
$ui = Join-Path $PSScriptRoot 'ui.ps1'
$exe = Join-Path $root 'target\release\cobdeck.exe'
New-Item -ItemType Directory -Force $work | Out-Null
New-Item -ItemType Directory -Force $shots | Out-Null

if (Get-Process -Name cobdeck -ErrorAction SilentlyContinue) {
    throw 'a cobdeck process is already running; close it before running the smoke test.'
}

if (-not $NoBuild) {
    & (Join-Path $PSScriptRoot 'build.ps1') -Release
    if ($LASTEXITCODE -ne 0) { throw 'release build failed' }
}
if (-not (Test-Path $exe)) {
    throw "missing $exe (run scripts\build.ps1 -Release)"
}

if (Test-Path $state) { Remove-Item -Recurse -Force $state }
New-Item -ItemType Directory -Force $state | Out-Null

function Invoke-Ui([hashtable]$Arguments) {
    try {
        $output = & $ui @Arguments 2>&1
    } catch {
        throw "ui.ps1 $($Arguments.Values -join ' ') failed: $($_.Exception.Message)"
    }
    return ($output -join "`n")
}

function Save-Shot([int]$processId, [string]$name) {
    $path = Join-Path $shots "$name.png"
    Invoke-Ui @{ Action = 'shot'; ProcessId = $processId; Out = $path } | Out-Null
    return $path
}

function Stop-App($process) {
    if ($null -eq $process) { return }
    try {
        if (-not $process.HasExited) {
            Invoke-Ui @{ Action = 'kill'; ProcessId = $process.Id } | Out-Null
        }
    } catch {
        try { $process.Kill() } catch { }
    }
    $process.WaitForExit(10000) | Out-Null
}

function Read-FrameBudget([string]$stateDir) {
    $log = Join-Path $stateDir 'cobdeck.log'
    if (-not (Test-Path $log)) {
        return @{ Summaries = 0; Frames = 0; AverageMs = 0.0; P95Ms = 0.0; MaxMs = 0.0 }
    }
    $frames = 0
    $weighted = 0.0
    $max = 0.0
    $p95 = 0.0
    $summaries = 0
    foreach ($line in Get-Content $log) {
        if ($line -match 'frame budget: render avg ([\d.]+) ms, P95 ([\d.]+) ms, max ([\d.]+) ms over (\d+) frames') {
            $avg = [double]$Matches[1]
            $windowP95 = [double]$Matches[2]
            $peak = [double]$Matches[3]
            $count = [int]$Matches[4]
            $summaries++
            $frames += $count
            $weighted += $avg * $count
            if ($peak -gt $max) { $max = $peak }
            if ($windowP95 -gt $p95) { $p95 = $windowP95 }
        }
    }
    $average = if ($frames -gt 0) { $weighted / $frames } else { 0.0 }
    return @{ Summaries = $summaries; Frames = $frames; AverageMs = $average; P95Ms = $p95; MaxMs = $max }
}

function Assert-NoCrash([string]$stateDir) {
    $panicFile = Join-Path $stateDir 'panic.log'
    if (Test-Path $panicFile) {
        $text = Get-Content $panicFile -Raw
        if ($text.Trim()) { throw "app panicked, see $panicFile`n$text" }
    }
    $log = Join-Path $stateDir 'cobdeck.log'
    if ((Test-Path $log) -and ((Get-Content $log -Raw) -match 'panicked at')) {
        throw "panic in $log"
    }
}

$env:COBDECK_STATE_DIR = $state
$env:COBDECK_FRAME_BUDGET = '1'
$env:RUST_LOG = 'cobdeck=debug'

Write-Host "== CobDeck v1 smoke =="
$process = $null
try {
    $process = Start-Process -FilePath $exe -WorkingDirectory $root -PassThru
    $geometry = Invoke-Ui @{ Action = 'wait'; ProcessId = $process.Id; TimeoutMs = 60000 }
    Start-Sleep -Milliseconds $SettleMs
    Save-Shot $process.Id 'startup' | Out-Null

    Invoke-Ui @{ Action = 'key'; ProcessId = $process.Id; Keys = '^+p'; WaitMs = 700 } | Out-Null
    Save-Shot $process.Id 'palette-open' | Out-Null
    Invoke-Ui @{ Action = 'key'; ProcessId = $process.Id; Keys = '{ESC}'; WaitMs = 500 } | Out-Null
    Save-Shot $process.Id 'palette-closed' | Out-Null

    Assert-NoCrash $state
    if ($process.HasExited) { throw 'app exited unexpectedly' }

    $budget = Read-FrameBudget $state
    $report = @(
        '# CobDeck v1 smoke report',
        '',
        "- exe: $exe",
        "- state: $state",
        "- window: $geometry",
        "- frame summaries: $($budget.Summaries)",
        "- frames sampled: $($budget.Frames)",
        "- render avg: $([Math]::Round($budget.AverageMs, 2)) ms",
        "- render P95: $([Math]::Round($budget.P95Ms, 2)) ms",
        "- pass: yes"
    )
    $reportPath = Join-Path $work 'report.md'
    Set-Content -Path $reportPath -Value $report -Encoding utf8
    Write-Output ($report -join "`n")
    Write-Output "report=$reportPath"
} finally {
    Stop-App $process
    if (-not $KeepState -and (Test-Path $state)) {
        Remove-Item -Recurse -Force $state
    }
}
