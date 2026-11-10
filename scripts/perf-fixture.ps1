# Generate the editor / Markdown preview fixtures used by
# `scripts\smoke.ps1 -Phases preview,bigfile` and by docs\PERF-VERIFY.md.
#
#   .\scripts\perf-fixture.ps1                 # target\perf-fixture
#   .\scripts\perf-fixture.ps1 -Out D:\tmp\f   # somewhere else
#
# `preview-370k.md` is assembled from the repository's own docs (headings,
# tables, fenced code, links, quotes) and stays under the 512 KB preview cap.
# `big-5mb.txt` is the editor's maximum buffer: 52k ASCII lines.
param(
    [string]$Out = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target\perf-fixture')
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
New-Item -ItemType Directory -Force $Out | Out-Null

$docs = @(
    'docs\CODE-REVIEW-2026-11-01.md',
    'docs\VSCODE-PARITY.md',
    'docs\VSCODE-PARITY-TODO.md',
    'docs\THEMING.md'
)
$text = ($docs | ForEach-Object { Get-Content (Join-Path $root $_) -Raw }) -join "`n"
$preview = Join-Path $Out 'preview-370k.md'
# No BOM: the preview parser sees the first character as content.
[System.IO.File]::WriteAllText($preview, $text)

# The editor's 5 MB ceiling. A StringBuilder avoids building 50k intermediate
# strings; the line is 99 'x' plus a newline so the buffer is pure ASCII.
$line = [string]::new([char]'x', 99) + "`n"
$sb = [System.Text.StringBuilder]::new(5 * 1024 * 1024)
# Stay just under the editor's 5 MiB truncation ceiling: a truncated buffer
# would not exercise the "caret at the end" case.
$limit = 5 * 1024 * 1024 - 100
while ($sb.Length -lt $limit) {
    [void]$sb.Append($line)
}
$big = Join-Path $Out 'big-5mb.txt'
[System.IO.File]::WriteAllText($big, $sb.ToString())

[pscustomobject]@{
    Preview      = $preview
    PreviewBytes = (Get-Item $preview).Length
    BigFile      = $big
    BigBytes     = (Get-Item $big).Length
}
