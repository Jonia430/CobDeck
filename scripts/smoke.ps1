# Real-window smoke test and frame-budget benchmark.
#
#   .\scripts\smoke.ps1                     # benchmark the large fixtures
#   .\scripts\smoke.ps1 -Scenario smoke     # quick functional pass on a small repo
#   .\scripts\smoke.ps1 -NoBuild            # reuse target\release\cobdeck.exe
#   .\scripts\smoke.ps1 -Phases tree,search # only some benchmark phases
#   .\scripts\smoke.ps1 -Phases preview,bigfile # large Markdown preview / 5 MiB editor
#
# The script launches the release binary with an isolated state directory
# (`COBDECK_STATE_DIR`), drives it through scripts\ui.ps1, screenshots each
# phase into target\smoke\shots and parses the `frame budget:` lines the app
# writes with `COBDECK_FRAME_BUDGET=1` + `RUST_LOG=cobdeck=debug`.
#
# The frame budget only covers element-tree construction. GPUI runs layout and
# paint inside its own frame callback, which the app cannot time; a construction
# average well under 16.7 ms is the pass condition recorded in
# docs\VSCODE-PARITY-TODO.md P6.
#
# Requires an interactive desktop session: the script moves the real mouse and
# sends real keystrokes. Do not use the machine while it runs.
param(
    [ValidateSet('smoke', 'bench')]
    [string]$Scenario = 'bench',
    [switch]$NoBuild,
    [switch]$KeepState,
    [string[]]$Phases = @('tree', 'git', 'search', 'diff', 'preview', 'bigfile'),
    [int]$ScrollTicks = 300,
    [int]$WheelIntervalMs = 60,
    [int]$SettleMs = 2500,
    [double]$FrameBudgetMs = 16.7
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$work = Join-Path $root 'target\smoke'
$shots = Join-Path $work 'shots'
$ui = Join-Path $PSScriptRoot 'ui.ps1'
$exe = Join-Path $root 'target\release\cobdeck.exe'
New-Item -ItemType Directory -Force $work | Out-Null
New-Item -ItemType Directory -Force $shots | Out-Null
$results = New-Object 'System.Collections.Generic.List[object]'
$reportPath = Join-Path $work 'report.md'
$startedAt = Get-Date

if (Get-Process -Name cobdeck -ErrorAction SilentlyContinue) {
    throw 'a cobdeck process is already running; close it before running the smoke test.'
}

if (-not $NoBuild) {
    & (Join-Path $PSScriptRoot 'build.ps1') -Release
    if ($LASTEXITCODE -ne 0) { throw 'release build failed' }
}
if (-not (Test-Path $exe)) { throw "missing $exe (run scripts\build.ps1 -Release)" }

$fixtures = $null
if ($Scenario -eq 'bench') {
    & (Join-Path $PSScriptRoot 'bench-fixture.ps1') | ForEach-Object { Write-Host $_ }
    $fixtures = @{
        Tree = Join-Path $root 'target\bench\tree'
        Repo = Join-Path $root 'target\bench\repo'
    }
    if (-not (Test-Path $fixtures.Tree)) { throw 'missing tree fixture' }
    if (-not (Test-Path $fixtures.Repo)) { throw 'missing repo fixture' }
}

function Write-Utf8([string]$path, [string]$text) {
    # No BOM: the app parses these files with serde_json.
    [System.IO.File]::WriteAllText($path, $text)
}

function New-WorkspaceState([string]$dir, [string]$workspaceRoot) {
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force $dir | Out-Null
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $state = @{
        version          = 1
        workspaces       = @(@{
            id             = 'w1'
            name           = (Split-Path -Leaf $workspaceRoot)
            root           = $workspaceRoot
            created_at     = $now
            show_terminals = $true
        })
        active_workspace = 'w1'
        next_id          = 2
    }
    Write-Utf8 (Join-Path $dir 'state.json') ($state | ConvertTo-Json -Depth 6 -Compress)
    Write-Utf8 (Join-Path $dir 'last-session.json') '{"kind":"local"}'

    $settings = @{
        language           = 'en'
        theme              = 'cobdeck'
        font_size          = 14
        window_width       = 1600
        window_height      = 900
        window_size_seeded = $true
        sidebar_width      = 248
        editor_width       = 580
        dock_width         = 288
        search             = @{
            max_results   = 20000
            use_gitignore = $true
            context_lines = 0
        }
        scm                = @{
            open_diff_on_click = $true
            untracked_changes  = 'mixed'
        }
    }
    Write-Utf8 (Join-Path $dir 'settings.json') ($settings | ConvertTo-Json -Depth 6 -Compress)
}

function New-EditorState([string]$dir, [string]$workspaceRoot, [string]$relativePath, [int]$cursor) {
    New-WorkspaceState $dir $workspaceRoot
    $editorState = @{
        version    = 1
        workspaces = @{
            w1 = @{
                open   = @(@{
                    path    = $relativePath
                    remote  = $false
                    cursor  = $cursor
                    preview = $false
                })
                active = 0
            }
        }
    }
    Write-Utf8 (Join-Path $dir 'workspace-state.json') ($editorState | ConvertTo-Json -Depth 8 -Compress)
}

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

function Get-WindowGeometry([int]$processId) {
    $text = Invoke-Ui @{ Action = 'wait'; ProcessId = $processId; TimeoutMs = 60000 }
    if ($text -notmatch 'size=(\d+)x(\d+).*dpi=(\d+)') {
        throw "cannot parse window geometry: $text"
    }
    $width = [int]$Matches[1]
    $height = [int]$Matches[2]
    $dpi = [int]$Matches[3]
    $scale = $dpi / 96.0
    return @{
        Width         = $width
        Height        = $height
        Dpi           = $dpi
        Scale         = $scale
        LogicalWidth  = $width / $scale
        LogicalHeight = $height / $scale
    }
}

function Start-App([string]$stateDir) {
    $env:COBDECK_STATE_DIR = $stateDir
    $env:RUST_LOG = 'cobdeck=debug'
    # Keep in sync with `cob_brand::FRAME_BUDGET_ENV`.
    $env:COBDECK_FRAME_BUDGET = '1'
    $process = Start-Process -FilePath $exe -PassThru -WorkingDirectory $root
    Start-Sleep -Milliseconds 500
    return $process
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
        # The construction-time summary also carries the P95 the motion gate
        # uses; older logs without P95 are ignored.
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

function Assert-NoCrash([string]$stateDir, [string]$phase) {
    $panicFile = Join-Path $stateDir 'panic.log'
    if (Test-Path $panicFile) {
        $text = Get-Content $panicFile -Raw
        if ($text.Trim()) { throw "${phase}: app panicked, see $panicFile`n$text" }
    }
    $log = Join-Path $stateDir 'cobdeck.log'
    if (Test-Path $log) {
        $text = Get-Content $log -Raw
        if ($text -match 'panicked at') { throw "${phase}: panic in $log" }
    }
}

function Save-PhaseResult([string]$phase, $budget, [bool]$processAlive) {
    if (-not $processAlive) { throw "${phase}: app exited unexpectedly" }
    # The smoke scenario checks that the window survives the interactions;
    # only the benchmark has to produce frame summaries.
    $pass = if ($Scenario -eq 'bench') {
        $budget.Summaries -gt 0 -and $budget.AverageMs -lt $FrameBudgetMs
    } else {
        $true
    }
    $row = [pscustomobject]@{
        Phase     = $phase
        Frames    = $budget.Frames
        AverageMs = [Math]::Round($budget.AverageMs, 2)
        P95Ms     = [Math]::Round($budget.P95Ms, 2)
        MaxMs     = [Math]::Round($budget.MaxMs, 2)
        Pass      = $pass
    }
    $results.Add($row)
    Write-Host ("{0}: frames={1} avg={2} ms p95={3} ms max={4} ms" -f
        $phase, $budget.Frames, $row.AverageMs, $row.P95Ms, $row.MaxMs)
}

# Layout coordinates are logical pixels from the window content origin and
# mirror the constants in apps\desktop\src\app.rs (TITLEBAR_HEIGHT 30,
# DOCK_RAIL_WIDTH 46, DOCK_RAIL buttons 42 high with 4 gap and 8 top padding).
$TITLEBAR = 30.0
$RAIL_WIDTH = 46.0
$RAIL_FILES_Y = $TITLEBAR + 8 + 21
$RAIL_SEARCH_Y = $RAIL_FILES_Y + 46
$RAIL_GIT_Y = $RAIL_SEARCH_Y + 46

function Convert-Point($geometry, [double]$logicalX, [double]$logicalY) {
    return @(
        [int][Math]::Round($logicalX * $geometry.Scale),
        [int][Math]::Round($logicalY * $geometry.Scale)
    )
}

function Open-PaletteCommand($rect, [string]$text) {
    Invoke-Ui @{ Action = 'key'; ProcessId = $rect.ProcessId; Keys = '^+p' } | Out-Null
    Start-Sleep -Milliseconds 400
    Invoke-Ui @{ Action = 'type'; ProcessId = $rect.ProcessId; Text = $text } | Out-Null
    Start-Sleep -Milliseconds 1000
    Invoke-Ui @{ Action = 'key'; ProcessId = $rect.ProcessId; Keys = '{ENTER}' } | Out-Null
    Start-Sleep -Milliseconds 1500
}

function Click-Point($rect, [double]$logicalX, [double]$logicalY, [int]$waitMs) {
    $g = $rect.Geometry
    $point = Convert-Point $g $logicalX $logicalY
    Invoke-Ui @{ Action = 'click'; ProcessId = $rect.ProcessId;
        X = $point[0]; Y = $point[1]; WaitMs = $waitMs } | Out-Null
    return $point
}

function Scroll-Point($rect, [double]$logicalX, [double]$logicalY) {
    $g = $rect.Geometry
    $point = Convert-Point $g $logicalX $logicalY
    Invoke-Ui @{ Action = 'scroll'; ProcessId = $rect.ProcessId;
        X = $point[0]; Y = $point[1]; Y2 = -$ScrollTicks; Alternate = $true;
        IntervalMs = $WheelIntervalMs; WaitMs = 300 } | Out-Null
}

function Invoke-BenchPhase(
    [string]$name,
    [string]$workspaceRoot,
    [scriptblock]$steps,
    [scriptblock]$Prepare = $null
) {
    $stateDir = Join-Path $work "state-$name"
    if ($Prepare) {
        & $Prepare $stateDir $workspaceRoot
    } else {
        New-WorkspaceState $stateDir $workspaceRoot
    }
    Write-Host "== phase $name =="
    $process = $null
    try {
        $process = Start-App $stateDir
        $geometry = Get-WindowGeometry $process.Id
        $script:lastGeometry = $geometry
        Start-Sleep -Milliseconds $SettleMs
        $rect = @{ Geometry = $geometry; ProcessId = $process.Id; StateDir = $stateDir }
        & $steps $rect
        Start-Sleep -Milliseconds 500
        Assert-NoCrash $stateDir $name
        Save-PhaseResult $name (Read-FrameBudget $stateDir) (-not $process.HasExited)
    } finally {
        Stop-App $process
        if (-not $KeepState -and (Test-Path $stateDir)) {
            Remove-Item -Recurse -Force $stateDir
        }
    }
}

# Keep the dock's centre and the editor column derivable from the settings the
# script writes: dock panel 288 wide, rail 46, one-pixel splitters.
$DOCK_PANEL = 288.0
$EDITOR_PANEL = 580.0
$SPLITTER = 1.0
function Dock-CenterX($g) { return $g.LogicalWidth - ($RAIL_WIDTH + $SPLITTER + $DOCK_PANEL / 2) }
function Dock-Left($g) { return $g.LogicalWidth - ($RAIL_WIDTH + $SPLITTER + $DOCK_PANEL) }
function Editor-CenterX($g) { return $g.LogicalWidth - ($RAIL_WIDTH + $SPLITTER + $DOCK_PANEL + $SPLITTER + $EDITOR_PANEL / 2) }

if ($Scenario -eq 'bench') {
    if ($Phases -contains 'tree') {
        Invoke-BenchPhase 'tree' $fixtures.Tree {
            param($rect)
            $g = $rect.Geometry
            # Expand the first directory: its disclosure arrow is at the left
            # edge of the first tree row, below the FILES header.
            Click-Point $rect ((Dock-Left $g) + 12) ($TITLEBAR + 25 + 12) 800 | Out-Null
            Save-Shot $rect.ProcessId 'bench-tree-before' | Out-Null
            Scroll-Point $rect (Dock-CenterX $g) ($g.LogicalHeight * 0.55)
            Save-Shot $rect.ProcessId 'bench-tree-after' | Out-Null
        }
    }

    if ($Phases -contains 'git') {
        Invoke-BenchPhase 'git' $fixtures.Repo {
            param($rect)
            $g = $rect.Geometry
            # The rail is deterministic; the palette can lose an Enter while a
            # freshly started window is still settling.
            Click-Point $rect ($g.LogicalWidth - 23) $RAIL_GIT_Y 1500 | Out-Null
            Save-Shot $rect.ProcessId 'bench-git-before' | Out-Null
            Scroll-Point $rect (Dock-CenterX $rect.Geometry) ($rect.Geometry.LogicalHeight * 0.55)
            Save-Shot $rect.ProcessId 'bench-git-after' | Out-Null
        }
    }

    if ($Phases -contains 'search') {
        Invoke-BenchPhase 'search' $fixtures.Repo {
            param($rect)
            $g = $rect.Geometry
            Click-Point $rect ($g.LogicalWidth - 23) $RAIL_SEARCH_Y 800 | Out-Null
            Click-Point $rect (Dock-CenterX $g) ($TITLEBAR + 20) 300 | Out-Null
            Invoke-Ui @{ Action = 'type'; ProcessId = $rect.ProcessId; Text = 'needle'; WaitMs = 400 } | Out-Null
            Invoke-Ui @{ Action = 'key'; ProcessId = $rect.ProcessId; Keys = '{ENTER}'; WaitMs = 3000 } | Out-Null
            Save-Shot $rect.ProcessId 'bench-search-before' | Out-Null
            Scroll-Point $rect (Dock-CenterX $g) ($g.LogicalHeight * 0.6)
            Save-Shot $rect.ProcessId 'bench-search-after' | Out-Null
        }
    }

    if ($Phases -contains 'diff') {
        Invoke-BenchPhase 'diff' $fixtures.Repo {
            param($rect)
            $g = $rect.Geometry
            Click-Point $rect ($g.LogicalWidth - 23) $RAIL_GIT_Y 1500 | Out-Null
            # The panel starts in tree view, which puts the `mod` folder first.
            # Switch to the flat list so big.txt is the first row: the toggle
            # sits at the right of the branch row.
            Click-Point $rect ($g.LogicalWidth - 140) 56 500 | Out-Null
            # First changed row (24px) below the CHANGES header, whose top is
            # about 200 logical pixels down (branch row + commit block).
            Click-Point $rect ((Dock-Left $g) + 40) 244 2500 | Out-Null
            Save-Shot $rect.ProcessId 'bench-diff-open' | Out-Null
            Scroll-Point $rect (Editor-CenterX $g) ($g.LogicalHeight * 0.55)
            Save-Shot $rect.ProcessId 'bench-diff-after' | Out-Null
        }
    }

    # Editor scenarios: a 475 KB Markdown preview (virtualized by block) and
    # the 5 MiB editor buffer with the caret at the end (the O(1) line-index /
    # dirty-flag paths). Fixtures are generated once and reused by both
    # phases; see docs/PERF-VERIFY.md.
    if (($Phases -contains 'preview') -or ($Phases -contains 'bigfile')) {
        $editorRoot = Join-Path $work 'editor-fixture'
        & (Join-Path $PSScriptRoot 'perf-fixture.ps1') -Out $editorRoot | Out-Null
    }

    if ($Phases -contains 'preview') {
        Invoke-BenchPhase 'preview' $editorRoot {
            param($rect)
            $g = $rect.Geometry
            # Focus the editor tab, then toggle the rendered preview with the
            # global chord. The editor panel is right-anchored and its width
            # comes from the settings the script writes.
            $editorLeft = $g.LogicalWidth - (
                $RAIL_WIDTH + $SPLITTER + $DOCK_PANEL + $SPLITTER + $EDITOR_PANEL
            )
            Click-Point $rect ($editorLeft + 60) ($TITLEBAR + 22) 500 | Out-Null
            Invoke-Ui @{ Action = 'key'; ProcessId = $rect.ProcessId; Keys = '^+v'; WaitMs = 1500 } | Out-Null
            Save-Shot $rect.ProcessId 'bench-preview-top' | Out-Null
            Scroll-Point $rect (Editor-CenterX $g) ($g.LogicalHeight * 0.55)
            Save-Shot $rect.ProcessId 'bench-preview-scrolled' | Out-Null
        } {
            param($stateDir, $workspaceRoot)
            New-EditorState $stateDir $workspaceRoot 'preview-370k.md' 0
        }
    }

    if ($Phases -contains 'bigfile') {
        Invoke-BenchPhase 'bigfile' $editorRoot {
            param($rect)
            $g = $rect.Geometry
            Save-Shot $rect.ProcessId 'bench-bigfile-top' | Out-Null
            Scroll-Point $rect (Editor-CenterX $g) ($g.LogicalHeight * 0.55)
            Save-Shot $rect.ProcessId 'bench-bigfile-scrolled' | Out-Null
        } {
            param($stateDir, $workspaceRoot)
            $length = (Get-Item (Join-Path $workspaceRoot 'big-5mb.txt')).Length
            New-EditorState $stateDir $workspaceRoot 'big-5mb.txt' ([int]$length)
        }
    }
} else {
    # Functional smoke: a small repository built on the fly, then the Git
    # panel, a content search and a screenshot of each.
    $smokeRoot = Join-Path $work 'smoke-workspace'
    if (Test-Path $smokeRoot) { Remove-Item -Recurse -Force $smokeRoot }
    New-Item -ItemType Directory -Force $smokeRoot | Out-Null
    $hello = Join-Path $smokeRoot 'hello.txt'
    [System.IO.File]::WriteAllText($hello, "hello smoke`nneedle one`nneedle two`n")
    [System.IO.File]::WriteAllText((Join-Path $smokeRoot 'other.txt'), "other file`n")
    $gitCmd = Get-Command git.exe -ErrorAction SilentlyContinue
    $git = if ($gitCmd) { $gitCmd.Source } else { 'git' }
    & $git init -q -b main $smokeRoot
    & $git -C $smokeRoot config user.email 'smoke@example.invalid'
    & $git -C $smokeRoot config user.name 'CobDeck Smoke'
    & $git -C $smokeRoot add -A
    & $git -C $smokeRoot commit -q -m 'smoke base'
    [System.IO.File]::WriteAllText($hello, "hello smoke`nneedle one changed`nneedle two`nthird line`n")

    $stateDir = Join-Path $work 'state-smoke'
    New-WorkspaceState $stateDir $smokeRoot
    Write-Host '== scenario smoke =='
    $process = $null
    try {
        $process = Start-App $stateDir
        $geometry = Get-WindowGeometry $process.Id
        $script:lastGeometry = $geometry
        Start-Sleep -Milliseconds $SettleMs
        $rect = @{ Geometry = $geometry; ProcessId = $process.Id; StateDir = $stateDir }
        Save-Shot $process.Id 'smoke-startup' | Out-Null
        # Regression: Esc must close the command palette. If it stays open,
        # the click below hits the backdrop instead of the FILES row and the
        # save assertion at the end fails.
        Invoke-Ui @{ Action = 'key'; ProcessId = $process.Id; Keys = '^+p'; WaitMs = 600 } | Out-Null
        Invoke-Ui @{ Action = 'key'; ProcessId = $process.Id; Keys = '{ESC}'; WaitMs = 600 } | Out-Null
        # Open the first FILES row, edit and save: this covers the unified
        # read/write service on a real window.
        Click-Point $rect ((Dock-Left $geometry) + 40) ($TITLEBAR + 37) 1500 | Out-Null
        Invoke-Ui @{ Action = 'type'; ProcessId = $process.Id; Text = 'smoke-edit '; WaitMs = 400 } | Out-Null
        Invoke-Ui @{ Action = 'key'; ProcessId = $process.Id; Keys = '^s'; WaitMs = 1200 } | Out-Null
        Save-Shot $process.Id 'smoke-editor' | Out-Null
        Open-PaletteCommand $rect 'Git'
        Save-Shot $process.Id 'smoke-git' | Out-Null
        Click-Point $rect ($geometry.LogicalWidth - 23) $RAIL_SEARCH_Y 800 | Out-Null
        Click-Point $rect (Dock-CenterX $geometry) ($TITLEBAR + 20) 300 | Out-Null
        Invoke-Ui @{ Action = 'type'; ProcessId = $process.Id; Text = 'needle'; WaitMs = 400 } | Out-Null
        Invoke-Ui @{ Action = 'key'; ProcessId = $process.Id; Keys = '{ENTER}'; WaitMs = 2000 } | Out-Null
        Save-Shot $process.Id 'smoke-search' | Out-Null
        Assert-NoCrash $stateDir 'smoke'
        Save-PhaseResult 'smoke' (Read-FrameBudget $stateDir) (-not $process.HasExited)
    } finally {
        Stop-App $process
        if (-not $KeepState -and (Test-Path $stateDir)) {
            Remove-Item -Recurse -Force $stateDir
        }
    }
    $saved = [System.IO.File]::ReadAllText($hello)
    if ($saved -notmatch 'smoke-edit') {
        throw 'the editor save did not reach hello.txt'
    }
}

$endedAt = Get-Date
$lines = @()
$lines += '# CobDeck smoke / frame-budget report'
$lines += ''
$lines += "- started: $($startedAt.ToString('s'))"
$lines += "- finished: $($endedAt.ToString('s'))"
$lines += "- exe: $exe"
$lines += "- scenario: $Scenario"
$lines += "- shots: $shots"
if ($null -ne $script:lastGeometry) {
    $g = $script:lastGeometry
    $lines += ("- window: {0}x{1} physical, {2}x{3} logical, dpi {4} (scale {5:N2})" -f
        $g.Width, $g.Height, [Math]::Round($g.LogicalWidth), [Math]::Round($g.LogicalHeight),
        $g.Dpi, $g.Scale)
}
$lines += ''
$lines += '| phase | frames sampled | render avg (ms) | render P95 (ms) | render max (ms) | < 16.7 ms |'
$lines += '| --- | ---: | ---: | ---: | ---: | :---: |'
foreach ($row in $results) {
    $mark = if ($row.Pass) { 'yes' } else { 'NO' }
    $lines += "| $($row.Phase) | $($row.Frames) | $($row.AverageMs) | $($row.P95Ms) | $($row.MaxMs) | $mark |"
}
$lines += ''
if ($Scenario -eq 'bench') {
    $lines += 'Render timing covers element-tree construction only; GPUI layout and paint are outside the app.'
}
Write-Utf8 $reportPath (($lines -join "`n") + "`n")
Write-Output ''
Get-Content $reportPath
Write-Output "report=$reportPath"

$failed = @($results | Where-Object { -not $_.Pass })
if ($failed.Count -gt 0) {
    Write-Error "$($failed.Count) phase(s) did not produce a frame-budget summary below $FrameBudgetMs ms."
    exit 1
}
