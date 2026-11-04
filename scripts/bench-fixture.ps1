# Generates the large workspaces used by scripts\smoke.ps1 -Scenario bench.
#
#   .\scripts\bench-fixture.ps1                # full fixture (slow: ~100k files)
#   .\scripts\bench-fixture.ps1 -Clean         # remove and regenerate
#   .\scripts\bench-fixture.ps1 -TreeFiles 1000 -ChangedFiles 50 -DiffLines 100 -SearchHits 200
#
# Fixtures land under target\bench (a build artifact directory, not committed):
#
#   tree\   <TreeFiles> files spread over 200 directories, no Git metadata
#   repo\   a Git repository with <ChangedFiles> modified files, a file whose
#           diff has about <DiffLines> lines, and <SearchHits> "needle" hits
#
# The sizes match docs\VSCODE-PARITY-TODO.md P6: 100k file tree, 2k Git
# changes, 10k diff lines and 20k search results.
param(
    [int]$TreeFiles = 100000,
    [int]$ChangedFiles = 2000,
    [int]$DiffLines = 10000,
    [int]$SearchHits = 20000,
    [int]$TreeDirs = 200,
    [int]$SearchFiles = 200,
    [string]$Root = '',
    [switch]$Clean,
    [switch]$SkipTree,
    [switch]$SkipRepo
)
$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $Root) { $Root = Join-Path $repoRoot 'target\bench' }
$Root = [System.IO.Path]::GetFullPath($Root)

if ($Clean -and (Test-Path $Root)) {
    Remove-Item -Recurse -Force $Root
}
New-Item -ItemType Directory -Force $Root | Out-Null

$git = Get-Command git.exe -ErrorAction SilentlyContinue
if (-not $git) { $git = Get-Command git -ErrorAction SilentlyContinue }
if (-not $git) { throw 'git is required to build the benchmark repository.' }

function Write-FixtureFiles([string]$directory, [int]$count, [string]$template) {
    for ($i = 0; $i -lt $count; $i++) {
        $name = $template -f $i
        [System.IO.File]::WriteAllText(
            (Join-Path $directory $name),
            "fixture line for $name`n")
    }
}

# --- 100k file tree -------------------------------------------------------
$tree = Join-Path $Root 'tree'
$treeMarker = Join-Path $tree '.bench-ok'
if (-not $SkipTree -and -not (Test-Path $treeMarker)) {
    $started = Get-Date
    if (Test-Path $tree) { Remove-Item -Recurse -Force $tree }
    New-Item -ItemType Directory -Force $tree | Out-Null
    $perDir = [int][Math]::Ceiling($TreeFiles / [double]$TreeDirs)
    for ($d = 0; $d -lt $TreeDirs; $d++) {
        $dir = Join-Path $tree ('dir{0:d3}' -f $d)
        New-Item -ItemType Directory -Force $dir | Out-Null
        Write-FixtureFiles $dir $perDir 'file{0:d4}.txt'
    }
    Set-Content -Path $treeMarker -Value "files=$($perDir * $TreeDirs) dirs=$TreeDirs"
    Write-Host ("tree fixture: {0:N0} files in {1} dirs ({2:N1}s)" -f
        ($perDir * $TreeDirs), $TreeDirs, ((Get-Date) - $started).TotalSeconds)
} elseif (-not $SkipTree) {
    Write-Host "tree fixture: already present at $tree"
}

# --- Git repository -------------------------------------------------------
$repo = Join-Path $Root 'repo'
# Inside .git so the marker never shows up as an untracked change.
$repoMarker = Join-Path $repo '.git\bench-ok'
if (-not $SkipRepo -and -not (Test-Path $repoMarker)) {
    $started = Get-Date
    if (Test-Path $repo) { Remove-Item -Recurse -Force $repo }
    New-Item -ItemType Directory -Force $repo | Out-Null
    & $git.Source init -q -b main $repo
    if ($LASTEXITCODE -ne 0) { throw 'git init failed' }
    & $git.Source -C $repo config user.email 'bench@example.invalid'
    & $git.Source -C $repo config user.name 'CobDeck Bench'
    & $git.Source -C $repo config core.autocrlf false

    # Modified tracked files: the Git panel's 2k change list.
    $mod = Join-Path $repo 'mod'
    New-Item -ItemType Directory -Force $mod | Out-Null
    for ($i = 0; $i -lt $ChangedFiles; $i++) {
        $name = 'f{0:d4}.txt' -f $i
        [System.IO.File]::WriteAllText(
            (Join-Path $mod $name),
            "base line $i`n")
    }

    # One file whose worktree diff is about DiffLines long: every second line
    # changes, so the diff holds roughly half removed and half added lines.
    $big = Join-Path $repo 'big.txt'
    $lines = New-Object 'System.Collections.Generic.List[string]'
    for ($i = 0; $i -lt $DiffLines; $i++) {
        $lines.Add("line $i base")
    }
    [System.IO.File]::WriteAllLines($big, $lines)

    # Search fixture: SearchHits needle occurrences over SearchFiles files.
    $searchDir = Join-Path $repo 'search'
    New-Item -ItemType Directory -Force $searchDir | Out-Null
    $perFile = [int][Math]::Ceiling($SearchHits / [double]$SearchFiles)
    for ($f = 0; $f -lt $SearchFiles; $f++) {
        $body = New-Object 'System.Collections.Generic.List[string]'
        for ($i = 0; $i -lt $perFile; $i++) {
            $body.Add("needle hit $i in file $f")
        }
        [System.IO.File]::WriteAllLines(
            (Join-Path $searchDir ('s{0:d3}.txt' -f $f)), $body)
    }

    & $git.Source -C $repo add -A
    if ($LASTEXITCODE -ne 0) { throw 'git add failed' }
    & $git.Source -C $repo commit -q -m 'bench fixture base'
    if ($LASTEXITCODE -ne 0) { throw 'git commit failed' }

    # Dirty the worktree so the Git panel has ChangedFiles modifications and
    # big.txt has a large diff.
    for ($i = 0; $i -lt $ChangedFiles; $i++) {
        $name = 'f{0:d4}.txt' -f $i
        [System.IO.File]::WriteAllText(
            (Join-Path $mod $name),
            "base line $i`nchanged line $i`n")
    }
    for ($i = 0; $i -lt $DiffLines; $i += 2) {
        $lines[$i] = "line $i changed"
    }
    [System.IO.File]::WriteAllLines($big, $lines)

    Set-Content -Path $repoMarker -Value "changed=$ChangedFiles diff=$DiffLines search=$SearchHits"
    Write-Host ("repo fixture: {0} changed files, {1} diff lines, {2} search hits ({3:N1}s)" -f
        $ChangedFiles, $DiffLines, $SearchHits, ((Get-Date) - $started).TotalSeconds)
} elseif (-not $SkipRepo) {
    Write-Host "repo fixture: already present at $repo"
}

Write-Output "root=$Root"
Write-Output "tree=$tree"
Write-Output "repo=$repo"
