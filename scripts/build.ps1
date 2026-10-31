# Build CobDeck on Windows with the Rust GNU + MinGW toolchain.
#
#   .\scripts\build.ps1                 # debug build
#   .\scripts\build.ps1 -Release        # release build
#   .\scripts\build.ps1 -Run            # build and launch
#   .\scripts\build.ps1 -Release -Sign  # build, then sign the exe
#
# Set MINGW_PREFIX if your MinGW lives somewhere other than the
# auto-detected locations. The MSVC toolchain works without this script.

param(
    [switch]$Release,
    [switch]$Run,
    [switch]$Sign,
    [switch]$SelfSigned
)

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

$cargoArgs = @('build', '-p', 'cobdeck')
if ($Release) { $cargoArgs += '--release' }

Write-Host "cargo $($cargoArgs -join ' ')"
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if ($Sign) {
    $exe = if ($Release) { 'target\release\cobdeck.exe' } else { 'target\debug\cobdeck.exe' }
    $signArgs = @{ Path = (Join-Path $root $exe) }
    if ($SelfSigned) { $signArgs.SelfSigned = $true }
    & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Run) {
    # The package also builds `cobdeck-demo`; name the binary explicitly so
    # `cargo run` never has to guess.
    $runArgs = @('run', '-p', 'cobdeck', '--bin', 'cobdeck')
    if ($Release) { $runArgs += '--release' }
    & cargo @runArgs
}
