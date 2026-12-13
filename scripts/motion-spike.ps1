# Motion spike: measure the command-palette enter animation in a real window.
#
#   powershell -ExecutionPolicy Bypass -File ./scripts/motion-spike.ps1
#   powershell -ExecutionPolicy Bypass -File ./scripts/motion-spike.ps1 -Cycles 40
#
# Opens and closes the command palette repeatedly against the release binary,
# then reads the `FrameBudget` summaries from the app log. This replaces the
# "record a GIF and eyeball it" step for the frame-cost half of P6-6: the
# numbers decide whether the animation stays. A screenshot of the settled
# palette is written next to the log so the end state can be checked too.
#
# The run needs an interactive desktop session and a release build
# (scripts\build.ps1 -Release). Exit code 1 means the spike found a problem:
# no frame summaries, P95 above the motion gate, or the app disabled motion.

param(
    [string]$Exe = '',
    [int]$Cycles = 60,
    [int]$OpenMs = 220,
    [int]$CloseMs = 160,
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root 'target\release\cobdeck.exe' }
if (-not (Test-Path $Exe)) {
    throw "release binary not found: $Exe (run scripts\build.ps1 -Release)"
}
if (-not $OutDir) { $OutDir = Join-Path $root 'target\motion-spike' }
$run = Get-Date -Format 'yyyyMMdd-HHmmss'
$state = Join-Path $OutDir "state-$run"
$work = Join-Path $OutDir "work-$run"
New-Item -ItemType Directory -Force -Path $state, $work | Out-Null

$ui = Join-Path $PSScriptRoot 'ui.ps1'
$script:process = $null

function Invoke-Ui([string]$action, [hashtable]$extra = @{}) {
    $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $ui, '-Action', $action,
        '-ProcessId', $script:process.Id)
    # `$extra.Keys` would resolve the hashtable *value* named "Keys"; enumerate
    # entries instead.
    foreach ($entry in $extra.GetEnumerator()) {
        $arguments += @("-$($entry.Key)", [string]$entry.Value)
    }
    & powershell @arguments | Out-Null
}

$env:COBDECK_FRAME_BUDGET = '1'
$env:RUST_LOG = 'cobdeck=debug'
$env:COBDECK_STATE_DIR = $state

Write-Host "motion spike: exe=$Exe cycles=$Cycles state=$state"
$script:process = Start-Process -FilePath $Exe -WorkingDirectory $work -PassThru
try {
    Invoke-Ui 'wait' @{ TimeoutMs = 30000 }
    Invoke-Ui 'focus'
    for ($i = 0; $i -lt $Cycles; $i++) {
        Invoke-Ui 'key' @{ Keys = '^+p' }
        Start-Sleep -Milliseconds $OpenMs
        Invoke-Ui 'key' @{ Keys = '{ESC}' }
        Start-Sleep -Milliseconds $CloseMs
    }
    # A settled screenshot is not a GIF, but it is the frame the user reads.
    Invoke-Ui 'key' @{ Keys = '^+p' }
    Start-Sleep -Milliseconds 500
    Invoke-Ui 'shot' @{ Out = (Join-Path $OutDir "palette-$run.png") }
}
finally {
    try { Invoke-Ui 'kill' } catch { try { $script:process.Kill() } catch { } }
    $script:process.WaitForExit(10000) | Out-Null
}

$log = Join-Path $state 'cobdeck.log'
if (-not (Test-Path $log)) { throw "app log missing: $log" }

$frames = 0
$weighted = 0.0
$max = 0.0
$p95 = 0.0
$summaries = 0
foreach ($line in Get-Content $log) {
    if ($line -match 'frame budget: render avg ([\d.]+) ms, P95 ([\d.]+) ms, max ([\d.]+) ms over (\d+) frames') {
        $avg = [double]$Matches[1]
        $windowP95 = [double]$Matches[2]
        $parsedMax = [double]$Matches[3]
        $count = [int]$Matches[4]
        $summaries++
        $frames += $count
        $weighted += $avg * $count
        if ($windowP95 -gt $p95) { $p95 = $windowP95 }
        if ($parsedMax -gt $max) { $max = $parsedMax }
    }
}
$average = if ($frames -gt 0) { $weighted / $frames } else { 0.0 }
$gateTripped = Select-String -Path $log -Pattern 'motion disabled' -Quiet
$panicked = Select-String -Path $log -Pattern 'panicked at' -Quiet

Write-Host ''
Write-Host ('{0,-32} {1}' -f 'summaries', $summaries)
Write-Host ('{0,-32} {1}' -f 'frames sampled', $frames)
Write-Host ('{0,-32} {1:N2} ms' -f 'render avg', $average)
Write-Host ('{0,-32} {1:N2} ms' -f 'render P95', $p95)
Write-Host ('{0,-32} {1:N2} ms' -f 'render max', $max)
Write-Host ('{0,-32} {1}' -f 'gate tripped', $gateTripped)
Write-Host ('{0,-32} {1}' -f 'panicked', $panicked)

$passed = $summaries -gt 0 -and -not $gateTripped -and -not $panicked -and $p95 -le 8.0
if ($passed) {
    Write-Host "motion spike: PASS (P95 $([Math]::Round($p95, 2)) ms <= 8 ms)"
    exit 0
}
Write-Host 'motion spike: FAIL'
exit 1
