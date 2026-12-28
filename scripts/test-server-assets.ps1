# Synthetic headers exercise packaging checks without requiring all four runners.
$ErrorActionPreference = 'Stop'
$verify = Join-Path $PSScriptRoot 'verify-server-assets.ps1'
$targets = @('x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl',
             'x86_64-apple-darwin', 'aarch64-apple-darwin')
$headers = @(
    '7F454C4602010100000000000000000002003E00',
    '7F454C460201010000000000000000000300B700',
    'CFFAEDFE070000010300000002000000',
    'CFFAEDFE0C0000010000000002000000'
)
$parent = (New-Item -ItemType Directory -Force -Path (Join-Path $PSScriptRoot '../target')).FullName
$name = 'asset-test-' + [guid]::NewGuid().ToString('N')
$root = (New-Item -ItemType Directory -Path (Join-Path $parent $name)).FullName

function Write-AssetFixture([int]$Index, [string]$Hex) {
    $dir = New-Item -ItemType Directory -Force -Path (Join-Path $root $targets[$Index])
    $binary = Join-Path $dir.FullName 'cobdeck-server'
    $bytes = [byte[]]::new(64)
    for ($i = 0; $i -lt $Hex.Length; $i += 2) {
        $bytes[$i / 2] = [Convert]::ToByte($Hex.Substring($i, 2), 16)
    }
    [IO.File]::WriteAllBytes($binary, $bytes)
    $hash = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $dir.FullName 'SHA256SUMS') -Encoding ascii -Value "$hash  cobdeck-server"
}

function Assert-AssetRejected([string]$Pattern) {
    try {
        & $verify $root
    } catch {
        if ($_.Exception.Message -like $Pattern) { return }
        throw
    }
    throw "Expected rejection matching $Pattern"
}

try {
    Assert-AssetRejected 'Missing or empty*'
    for ($i = 0; $i -lt 4; $i++) { Write-AssetFixture $i $headers[$i] }
    $files = @(& $verify $root -PassThru)
    if ($files.Count -ne 4) { throw 'Expected all four assets' }
    # shasum -b writes "hash *name"; both manifest styles must verify.
    $firstManifest = Join-Path (Join-Path $root $targets[0]) 'SHA256SUMS'
    $firstHash = (Get-FileHash -LiteralPath $files[0].FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath $firstManifest -Encoding ascii -Value "$firstHash *cobdeck-server"
    if (@(& $verify $root -PassThru).Count -ne 4) { throw 'Expected binary-mode manifest to verify' }
    Remove-Item -LiteralPath $firstManifest -Force
    Assert-AssetRejected 'Missing server checksum*'
    Write-AssetFixture 0 $headers[0]
    for ($i = 0; $i -lt 4; $i++) {
        Write-AssetFixture $i $headers[$i -bxor 1]
        Assert-AssetRejected 'Wrong server format or architecture*'
        Write-AssetFixture $i $headers[$i]
    }
    Add-Content -LiteralPath $files[0].FullName -Value 'corrupt'
    Assert-AssetRejected 'Server checksum mismatch*'
    Write-Output 'Server asset verification tests passed'
} finally {
    if ((Resolve-Path -LiteralPath $root).Path -eq (Join-Path $parent $name)) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
