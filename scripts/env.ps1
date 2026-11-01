# Shared Windows build environment for CobDeck (Rust GNU + MinGW).
#
# Dot-source it, do not run it:
#
#   . (Join-Path $PSScriptRoot 'env.ps1')
#
# It exports PATH, CC, DLLTOOL and TEMP/TMP/TMPDIR, installs libktmw32.a into
# the GNU sysroot when it is missing, and defines $root (the repository root).
# It never changes the working directory, so callers keep their own
# `Set-Location $root`.

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
    $env:PATH = $cargoBin + ';' + $env:PATH
}
if (-not (Get-Command rustc -ErrorAction SilentlyContinue)) {
    throw "rustc not found. Install Rust and make sure %USERPROFILE%\.cargo\bin is available."
}

function Find-MinGW {
    $candidates = @(
        $env:MINGW_PREFIX,
        'C:\msys64\mingw64',
        (Join-Path $env:USERPROFILE '.local\msys2\mingw64')
    ) | Where-Object { $_ }

    foreach ($candidate in $candidates) {
        if (Test-Path (Join-Path $candidate 'bin\gcc.exe')) {
            return (Resolve-Path $candidate).Path
        }
    }
    return $null
}

$mingw = Find-MinGW
$hostTriple = (& rustc -vV | Select-String '^host:').ToString()
$isGnu = $hostTriple -match 'windows-gnu'

if ($mingw) {
    $env:PATH = (Join-Path $mingw 'bin') + ';' + $env:PATH
    $env:CC = Join-Path $mingw 'bin\gcc.exe'
    $dlltool = Join-Path $mingw 'bin\dlltool.exe'
    if (Test-Path $dlltool) {
        $env:DLLTOOL = $dlltool
    }

    # GPUI's `windows` crate imports ktmw32 via raw-dylib; the Rust GNU
    # self-contained libs do not ship that import library.
    $source = Join-Path $mingw 'lib\libktmw32.a'
    if (Test-Path $source) {
        $sysroot = (& rustc --print sysroot).Trim()
        $destDir = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained'
        $dest = Join-Path $destDir 'libktmw32.a'
        if ((Test-Path $destDir) -and -not (Test-Path $dest)) {
            Copy-Item $source $dest
            Write-Host "installed libktmw32.a into $destDir"
        }
    }
} elseif ($isGnu) {
    Write-Warning "Windows GNU toolchain detected, but gcc.exe was not found. Install MSYS2 MinGW-w64 GCC/binutils and set MINGW_PREFIX."
}

# cc-rs sometimes cannot create files in the per-user Temp directory on
# locked-down Windows accounts. Keep compiler temporaries inside the project.
$tmp = Join-Path $root 'target\tmp'
New-Item -ItemType Directory -Force $tmp | Out-Null
$env:TEMP = $tmp
$env:TMP = $tmp
$env:TMPDIR = $tmp
