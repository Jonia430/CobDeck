# Build CobDeck on Windows with the Rust GNU + MinGW toolchain.
#
#   .\scripts\build.ps1                  # debug build
#   .\scripts\build.ps1 -Release         # self-contained release exe
#   .\scripts\build.ps1 -Release -Package # portable directory + zip
#   .\scripts\build.ps1 -Run             # build and launch
#   .\scripts\build.ps1 -Release -Sign   # build, then sign the exe
#   .\scripts\build.ps1 -Alacritty       # force the old alacritty_terminal kernel
#
# Set MINGW_PREFIX if your MinGW lives somewhere other than the
# auto-detected locations. The MSVC toolchain works without this script.
#
# `-Release` embeds GPUI's HLSL bytecode at build time, so the resulting
# cobdeck.exe has no dependency on this machine's Cargo registry or Windows
# SDK. `-Package` additionally verifies that every imported DLL belongs to
# Windows itself and writes target\dist\CobDeck-win64-<version>\ plus
# target\dist\CobDeck-win64-<version>.zip, the version coming from
# [workspace.package] in Cargo.toml.
#
# The default kernel is the vendored libghostty-vt (`vt-ghostty` is a default
# feature; see docs/LIBGHOSTTY-VT.md). `-Alacritty` builds with
# `--no-default-features` instead. `-Ghostty` is accepted for compatibility --
# it is the default. Targets without a vendored library fall back to alacritty
# with a build warning.

param(
    [switch]$Release,
    [switch]$Run,
    [switch]$Sign,
    [switch]$SelfSigned,
    [switch]$Package,
    [switch]$Ghostty,
    [switch]$Alacritty
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

if ($Package -and -not $Release) {
    throw '-Package requires -Release.'
}
if ($Ghostty -and $Alacritty) {
    throw '-Ghostty and -Alacritty are mutually exclusive; the Ghostty kernel is already the default.'
}
if ($Release -and (-not $env:GPUI_FXC_PATH -or -not (Test-Path $env:GPUI_FXC_PATH))) {
    throw 'release builds need fxc.exe or the fxc shim at target\tools\fxc.exe. Run .\scripts\build.ps1 -Release again after fixing the shim build.'
}

# Default (and -Ghostty) builds the libghostty-vt kernel; -Alacritty opts out.
$useGhostty = -not $Alacritty
$cargoArgs = @('build', '-p', 'cobdeck')
if ($Release) { $cargoArgs += '--release' }
if ($Alacritty) { $cargoArgs += '--no-default-features' }

Write-Host "cargo $($cargoArgs -join ' ')"
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# portable-pty prefers a conpty.dll beside the executable; keep the vendored
# runtime next to the binary this script produced.
$exeDir = Join-Path $root $(if ($Release) { 'target\release' } else { 'target\debug' })
Install-ConPtyRuntime $exeDir

if ($Sign) {
    $exe = if ($Release) { 'target\release\cobdeck.exe' } else { 'target\debug\cobdeck.exe' }
    $signArgs = @{ Path = (Join-Path $root $exe) }
    if ($SelfSigned) { $signArgs.SelfSigned = $true }
    & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Package) {
    $exe = Join-Path $root 'target\release\cobdeck.exe'
    $distRoot = Join-Path $root 'target\dist'

    # The package name carries the workspace version (`cob-brand::VERSION`) so
    # several builds can sit side by side in target\dist.
    $version = $null
    $inWorkspacePackage = $false
    foreach ($line in Get-Content -Path (Join-Path $root 'Cargo.toml')) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[(.+)\]$') {
            $inWorkspacePackage = ($matches[1] -eq 'workspace.package')
            continue
        }
        if ($inWorkspacePackage -and $trimmed -match '^version\s*=\s*"([^"]+)"') {
            $version = $matches[1]
            break
        }
    }
    if (-not $version) {
        throw 'cannot read the workspace version from Cargo.toml [workspace.package].'
    }

    $packageName = "CobDeck-win64-$version"
    $dist = Join-Path $distRoot $packageName
    $zip = Join-Path $distRoot "$packageName.zip"

    $objdump = $null
    if ($mingw) {
        $candidate = Join-Path $mingw 'bin\objdump.exe'
        if (Test-Path $candidate) { $objdump = $candidate }
    }
    if (-not $objdump) {
        $command = Get-Command objdump -ErrorAction SilentlyContinue
        if ($command) { $objdump = $command.Source }
    }
    if (-not $objdump) {
        throw 'cannot verify the package: objdump.exe was not found (install MinGW binutils).'
    }

    & (Join-Path $PSScriptRoot 'verify-portable.ps1') -Exe $exe -Objdump $objdump
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
    if (Test-Path $zip) { Remove-Item -Force $zip }
    New-Item -ItemType Directory -Force $dist | Out-Null
    Copy-Item $exe (Join-Path $dist 'CobDeck.exe')
    # The vendored ConPTY host runs beside the exe; without it the inbox host
    # drops hidden-cursor moves and agent TUIs lose their IME anchor.
    $conptySource = Join-Path $root 'vendor\conpty\1.25.261109001\x64'
    foreach ($name in @('conpty.dll', 'OpenConsole.exe')) {
        Copy-Item (Join-Path $conptySource $name) (Join-Path $dist $name)
    }
    Copy-Item (Join-Path $root 'README.md') (Join-Path $dist 'README.md')
    Copy-Item (Join-Path $root 'LICENSE') (Join-Path $dist 'LICENSE')
    Copy-Item (Join-Path $root 'docs') (Join-Path $dist 'docs') -Recurse
    $licenses = Join-Path $dist 'LICENSES'
    New-Item -ItemType Directory -Force $licenses | Out-Null
    Copy-Item (Join-Path $root 'apps\desktop\resources\fonts\LICENSE') (Join-Path $licenses 'CaskaydiaMono.txt')
    Copy-Item (Join-Path $root 'vendor\conpty\1.25.261109001\LICENSE') (Join-Path $licenses 'conpty.txt')
    if ($useGhostty) {
        Copy-Item (Join-Path $root 'vendor\libghostty-vt\1.0.1\x86_64-windows-gnu\LICENSE') (Join-Path $licenses 'libghostty-vt.txt')
    }

    $notices = @'
CobDeck portable build
======================

Requirements: Windows 10/11 x64 with a Direct3D 11 capable GPU.

The folder is a single executable plus the ConPTY runtime (`conpty.dll` and
`OpenConsole.exe`). It does not need an installer, Visual C++ redistributable,
.NET, WebView2, MinGW runtime DLLs, or the Cargo/Windows SDK used to build it.
Every import is a Windows system DLL; fonts, icons and the GPUI shader
bytecode are embedded in the exe.

`conpty.dll`/`OpenConsole.exe` are Microsoft's official ConPTY host
(MIT, signed by Microsoft Corporation; see LICENSES\conpty.txt). CobDeck
prefers them over the inbox host because the inbox host does not report
cursor moves made while a program hides the cursor, which would leave the
IME composition at the end of the input box in agent TUIs.

Optional integrations:
  - local shell: PowerShell or cmd.exe (already part of Windows)
  - Git panel: git.exe on PATH
  - SSH: remote hosts only; SSH itself is built into CobDeck

Settings, workspaces, SSH sessions, themes and logs are stored in the .cobdeck
folder beside the exe, so this package is portable: copy the whole folder and
the data travels with it. Only when that folder is not writable (for example an
install under Program Files) does CobDeck fall back to %APPDATA%\cobdeck for
settings and %LOCALAPPDATA%\cobdeck for logs.

The executable is unsigned. Windows SmartScreen may show a warning for a
newly downloaded copy; use "More info -> Run anyway" or distribute a signed
build.
'@
    if ($useGhostty) {
        $notices += @'

This build uses the libghostty-vt terminal kernel.
libghostty-vt is MIT licensed; see LICENSES\libghostty-vt.txt.
'@
    }
    Set-Content -Path (Join-Path $dist 'PORTABLE.txt') -Value $notices -Encoding utf8

    Compress-Archive -Path (Join-Path $dist '*') -DestinationPath $zip
    Write-Host "portable package: $zip"
}

if ($Run) {
    # The package also builds `cobdeck-demo`; name the binary explicitly so
    # `cargo run` never has to guess.
    $runArgs = @('run', '-p', 'cobdeck', '--bin', 'cobdeck')
    if ($Release) { $runArgs += '--release' }
    if ($Alacritty) { $runArgs += '--no-default-features' }
    & cargo @runArgs
}
