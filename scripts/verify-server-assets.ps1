# Validate a downloaded cobdeck-server-assets bundle before packaging.
#
#   .\scripts\verify-server-assets.ps1 target\server-assets
#   .\scripts\verify-server-assets.ps1 target\server-assets -Targets x86_64-apple-darwin
#
# Both packaging scripts verify every target present in the bundle and place
# the binaries at <package>\server\<target>\cobdeck-server.
param(
    [Parameter(Mandatory)][string]$AssetRoot,
    [switch]$PassThru,
    # A native CI job can verify one target. Both packaging scripts pass the
    # targets present in the chosen bundle.
    [ValidateSet('x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl',
                 'x86_64-apple-darwin', 'aarch64-apple-darwin')]
    [string[]]$Targets = @('x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl',
                         'x86_64-apple-darwin', 'aarch64-apple-darwin')
)
$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $AssetRoot -PathType Container)) {
    throw "Server asset root not found: $AssetRoot"
}

# The manifest can be valid even when a runner uploaded the wrong binary.
function Assert-ServerArchitecture([string]$Path, [string]$Target) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        $header = $reader.ReadBytes(64)
    } finally {
        $reader.Dispose()
    }
    if ($header.Length -lt 64) { throw "Truncated server binary for $Target" }
    $arm = $Target.StartsWith('aarch64')
    if ($Target.EndsWith('-linux-musl')) {
        # Little-endian ELF64, executable or position-independent executable.
        $machine = if ($arm) { 183 } else { 62 }
        $valid = [BitConverter]::ToString($header, 0, 6) -eq '7F-45-4C-46-02-01' -and
            [BitConverter]::ToUInt16($header, 16) -in @(2, 3) -and
            [BitConverter]::ToUInt16($header, 18) -eq $machine
    } else {
        # Native thin Mach-O 64-bit executable. Check cputype and filetype.
        $cpu = if ($arm) { 0x0100000c } else { 0x01000007 }
        $valid = [BitConverter]::ToString($header, 0, 4) -eq 'CF-FA-ED-FE' -and
            [BitConverter]::ToUInt32($header, 4) -eq $cpu -and
            [BitConverter]::ToUInt32($header, 12) -eq 2
    }
    if (-not $valid) { throw "Wrong server format or architecture for $Target" }
}

foreach ($target in $Targets) {
    $dir = Join-Path $AssetRoot $target
    $binary = Join-Path $dir 'cobdeck-server'
    $manifest = Join-Path $dir 'SHA256SUMS'
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf) -or
        (Get-Item -LiteralPath $binary).Length -eq 0) {
        throw "Missing or empty server asset $binary"
    }
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
        throw "Missing server checksum file $manifest"
    }
    $expected = (Get-Content -LiteralPath $manifest -Raw).Trim()
    $actual = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash
    # shasum writes "hash  name" (text mode) or "hash *name" (binary mode).
    $expectedMatch = [regex]::Match($expected, '^([0-9A-Fa-f]{64})\s+\*?cobdeck-server$')
    if (-not $expectedMatch.Success -or $expectedMatch.Groups[1].Value -ne $actual) {
        throw "Server checksum mismatch for $target"
    }
    $item = Get-Item -LiteralPath $binary
    Assert-ServerArchitecture $item.FullName $target
    if ($PassThru) { $item }
}
