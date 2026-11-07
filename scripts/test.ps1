# Run the workspace tests with the same Windows GNU environment as build.ps1.
param([string]$Package = '')

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
    $env:PATH = $cargoBin + ';' + $env:PATH
}
if (-not (Get-Command rustc -ErrorAction SilentlyContinue)) {
    throw "rustc not found. Install Rust and make sure %USERPROFILE%\.cargo\bin is available."
}

$candidates = @(
    $env:MINGW_PREFIX,
    'C:\msys64\mingw64',
    (Join-Path $env:USERPROFILE '.local\msys2\mingw64')
) | Where-Object { $_ }

$mingw = $null
foreach ($candidate in $candidates) {
    if (Test-Path (Join-Path $candidate 'bin\gcc.exe')) {
        $mingw = $candidate
        $env:PATH = (Join-Path $candidate 'bin') + ';' + $env:PATH
        $env:CC = Join-Path $candidate 'bin\gcc.exe'
        $dlltool = Join-Path $candidate 'bin\dlltool.exe'
        if (Test-Path $dlltool) { $env:DLLTOOL = $dlltool }
        break
    }
}

if ($mingw) {
    $source = Join-Path $mingw 'lib\libktmw32.a'
    if (Test-Path $source) {
        $sysroot = (& rustc --print sysroot).Trim()
        $destDir = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained'
        $dest = Join-Path $destDir 'libktmw32.a'
        if ((Test-Path $destDir) -and -not (Test-Path $dest)) {
            Copy-Item $source $dest
        }
    }
}

$tmp = Join-Path $root 'target\tmp'
New-Item -ItemType Directory -Force $tmp | Out-Null
$env:TEMP = $tmp
$env:TMP = $tmp
$env:TMPDIR = $tmp

if ($Package) {
    & cargo test -p $Package
} else {
    & cargo test --workspace
}
$testExit = $LASTEXITCODE

# Kernel crates must never grow a dependency on gpui or the theme model.
& (Join-Path $PSScriptRoot 'check-layers.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

exit $testExit
