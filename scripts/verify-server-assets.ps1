# Validate a downloaded cobdeck-server-assets bundle before packaging.
param([Parameter(Mandatory)][string]$AssetRoot, [switch]$PassThru)
$ErrorActionPreference = 'Stop'
foreach ($target in @(
    'x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl',
    'x86_64-apple-darwin', 'aarch64-apple-darwin'
)) {
    $dir = Join-Path $AssetRoot $target
    $binary = Join-Path $dir 'cobdeck-server'
    $manifest = Join-Path $dir 'SHA256SUMS'
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf) -or
        (Get-Item -LiteralPath $binary).Length -eq 0) {
        throw "Missing or empty server asset $binary"
    }
    $expected = (Get-Content -LiteralPath $manifest -Raw).Trim()
    $actual = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash
    if ($expected -ne "$actual  cobdeck-server") {
        throw "Server checksum mismatch for $target"
    }
    if ($PassThru) { Get-Item -LiteralPath $binary }
}
