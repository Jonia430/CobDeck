# Run the workspace tests with the same Windows GNU environment as build.ps1.
param([string]$Package = '')

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
    $env:PATH = $cargoBin + ';' + $env:PATH
}

$candidates = @(
    $env:MINGW_PREFIX,
    'C:\msys64\mingw64',
    (Join-Path $env:USERPROFILE '.local\msys2\mingw64')
) | Where-Object { $_ }

foreach ($candidate in $candidates) {
    if (Test-Path (Join-Path $candidate 'bin\gcc.exe')) {
        $env:PATH = (Join-Path $candidate 'bin') + ';' + $env:PATH
        $env:CC = Join-Path $candidate 'bin\gcc.exe'
        $dlltool = Join-Path $candidate 'bin\dlltool.exe'
        if (Test-Path $dlltool) { $env:DLLTOOL = $dlltool }
        break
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
exit $LASTEXITCODE
