# Build CobDeck on Windows with the Rust GNU + MinGW toolchain.
#
#   .\scripts\build.ps1                   # debug build
#   .\scripts\build.ps1 -Release          # self-contained release exe
#   .\scripts\build.ps1 -Release -Package # portable directory + zip
#   .\scripts\build.ps1 -Run              # build and launch
#   .\scripts\build.ps1 -Release -Sign    # build, then sign the exe
#   .\scripts\build.ps1 -Alacritty        # force alacritty_terminal
#
# On feat/1.0-gpui-kit this builds apps/desktop-v1 (Cargo package
# cobdeck-v1), while keeping the historical command names and switches.
#
# -Release embeds GPUI's HLSL bytecode at build time. The resulting
# target\<profile>\cobdeck-v1.exe has no dependency on this machine's Cargo
# registry or Windows SDK. -Package verifies its imports and writes
# target\dist\CobDeck-win64-<version>\CobDeck.exe plus a zip. The version
# comes from [workspace.package] in Cargo.toml.
#
# libghostty-vt is the Cargo default. -Alacritty selects the temporary
# migration fallback; -Ghostty is accepted for compatibility.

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
    throw '-Ghostty and -Alacritty are mutually exclusive; libghostty-vt is the default.'
}
if ($Release -and (-not $env:GPUI_FXC_PATH -or -not (Test-Path $env:GPUI_FXC_PATH))) {
    throw 'release builds need fxc.exe or the fxc shim at target\tools\fxc.exe. Run .\scripts\build.ps1 -Release again after fixing the shim build.'
}

$useGhostty = -not $Alacritty
$env:COBDECK_TERM_BACKEND = if ($useGhostty) { 'ghostty' } else { 'alacritty' }
if ($useGhostty) { Assert-GhosttyCargoDefault }
$profileName = if ($Release) { 'release' } else { 'debug' }
$exeDir = Join-Path $root "target\$profileName"
$binary = Join-Path $exeDir 'cobdeck-v1.exe'

$cargoArgs = @('build', '-p', 'cobdeck-v1', '--bin', 'cobdeck-v1')
if ($Release) { $cargoArgs += '--release' }

Write-Host "cargo $($cargoArgs -join ' ')"
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# portable-pty prefers a conpty.dll beside the executable; keep the vendored
# runtime next to the binary this script produced.
Install-ConPtyRuntime $exeDir

if ($Sign) {
    $signArgs = @{ Path = $binary }
    if ($SelfSigned) { $signArgs.SelfSigned = $true }
    & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Package) {
    $distRoot = Join-Path $root 'target\dist'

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
    $resolvedDistRoot = [IO.Path]::GetFullPath($distRoot)
    $resolvedDist = [IO.Path]::GetFullPath($dist)
    if (-not $resolvedDist.StartsWith(
        $resolvedDistRoot + [IO.Path]::DirectorySeparatorChar,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "refusing to replace a package outside target\dist: $resolvedDist"
    }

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

    & (Join-Path $PSScriptRoot 'verify-portable.ps1') -Exe $binary -Objdump $objdump
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
    if (Test-Path $zip) { Remove-Item -Force $zip }
    New-Item -ItemType Directory -Force $dist | Out-Null
    Copy-Item $binary (Join-Path $dist 'CobDeck.exe')

    # The vendored ConPTY host runs beside the exe; without it the inbox host
    # drops hidden-cursor moves and agent TUIs lose their IME anchor.
    $conptySource = Join-Path $root 'vendor\conpty\1.25.261109001\x64'
    foreach ($name in @('conpty.dll', 'OpenConsole.exe')) {
        Copy-Item (Join-Path $conptySource $name) (Join-Path $dist $name)
    }

    Copy-Item (Join-Path $root 'LICENSE') (Join-Path $dist 'LICENSE')
    Copy-Item (Join-Path $root 'THIRD-PARTY-NOTICES.md') (
        Join-Path $dist 'THIRD-PARTY-NOTICES.md'
    )
    $licenses = Join-Path $dist 'LICENSES'
    New-Item -ItemType Directory -Force $licenses | Out-Null
    Copy-Item (Join-Path $root 'apps\desktop-v1\resources\fonts\LICENSE') (
        Join-Path $licenses 'CaskaydiaMono.txt'
    )
    Copy-Item (Join-Path $root 'vendor\conpty\1.25.261109001\LICENSE') (
        Join-Path $licenses 'conpty.txt'
    )
    if ($useGhostty) {
        Copy-Item (Join-Path $root 'vendor\libghostty-vt\1.0.1\x86_64-windows-gnu\LICENSE') (
            Join-Path $licenses 'libghostty-vt.txt'
        )
    }

    $notices = @"
CobDeck $version for Windows x64
================================

Requirements: Windows 10/11 x64 with a Direct3D 11 capable GPU.

This package contains the gpui-kit desktop shell. Run CobDeck.exe directly;
no installer, Visual C++ redistributable, .NET, WebView2 or Rust toolchain is
required.

conpty.dll and OpenConsole.exe are Microsoft's ConPTY host and must stay next
to CobDeck.exe. Fonts, icons and shader bytecode are embedded in the exe.

Settings, workspaces, SSH profiles and logs are stored in `.cobdeck` beside
CobDeck.exe. Set COBDECK_V1_STATE_DIR or COBDECK_STATE_DIR to choose another
directory.

Optional integrations:
  - local shell: PowerShell or cmd.exe
  - Git panel: git.exe on PATH
  - SSH: built into CobDeck

The executable is unsigned. Windows SmartScreen may warn when opening a newly
downloaded copy.
"@
    if ($useGhostty) {
        $notices += @"

This build uses the libghostty-vt terminal kernel.
libghostty-vt is MIT licensed; see LICENSES\libghostty-vt.txt.
"@
    }
    Set-Content -Path (Join-Path $dist 'PORTABLE.txt') -Value $notices -Encoding utf8

    Compress-Archive -Path (Join-Path $dist '*') -DestinationPath $zip
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "version: $version"
    Write-Host "portable package: $zip"
    Write-Host "sha256: $hash"
}

if ($Run) {
    $runArgs = @('run', '-p', 'cobdeck-v1', '--bin', 'cobdeck-v1')
    if ($Release) { $runArgs += '--release' }
    $stateLabel = if ($env:COBDECK_V1_STATE_DIR) {
        $env:COBDECK_V1_STATE_DIR
    } elseif ($env:COBDECK_STATE_DIR) {
        $env:COBDECK_STATE_DIR
    } else {
        $profileName = if ($Release) { 'release' } else { 'debug' }
        Join-Path $root "target\$profileName\.cobdeck"
    }
    Write-Host "state: $stateLabel"
    & cargo @runArgs
}
