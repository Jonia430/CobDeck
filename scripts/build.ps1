# Build CobDeck on Windows with the Rust GNU + MinGW toolchain.
#
#   .\scripts\build.ps1                   # debug build
#   .\scripts\build.ps1 -Release          # self-contained release exe
#   .\scripts\build.ps1 -Release -Package # portable directory + zip
#   .\scripts\build.ps1 -Run              # build and launch
#   .\scripts\build.ps1 -Release -Sign    # build, then sign the exe
#
# This builds apps/desktop (Cargo package cobdeck).
#
# -Release embeds GPUI's HLSL bytecode at build time. The resulting
# target\<profile>\cobdeck.exe has no dependency on this machine's Cargo
# registry or Windows SDK. -Package verifies its imports and writes
# target\dist\CobDeck-win64-<version>\CobDeck.exe plus a zip. The version
# comes from [workspace.package] in Cargo.toml.
#
param(
    [switch]$Release,
    [switch]$Run,
    [switch]$Sign,
    [switch]$SelfSigned,
    [switch]$Package,
    # Unpacked cobdeck-server-assets CI artifact, including all four targets.
    [string]$ServerAssetsDir
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
Set-Location $root

if ($Package -and -not $Release) {
    throw '-Package requires -Release.'
}
$serverAssets = Join-Path $root 'apps\desktop\resources\server'
if ($ServerAssetsDir) {
    if (-not $Package) { throw '-ServerAssetsDir requires -Package.' }
    $serverAssets = (Resolve-Path -LiteralPath $ServerAssetsDir).Path
    $verifiedAssets = & (Join-Path $PSScriptRoot 'verify-server-assets.ps1') $serverAssets -PassThru
} elseif ($Package -and -not (Test-Path $serverAssets -PathType Container)) {
    Write-Warning 'Packaging without server assets. Remote workspaces will be unavailable.'
}
if ($Release -and (-not $env:GPUI_FXC_PATH -or -not (Test-Path $env:GPUI_FXC_PATH))) {
    throw 'release builds need fxc.exe or the fxc shim at target\tools\fxc.exe. Run .\scripts\build.ps1 -Release again after fixing the shim build.'
}

$profileName = if ($Release) { 'release' } else { 'debug' }
$exeDir = Join-Path $root "target\$profileName"
$binary = Join-Path $exeDir 'cobdeck.exe'

$cargoArgs = @('build', '-p', 'cobdeck', '--bin', 'cobdeck')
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

    if ($ServerAssetsDir) {
        foreach ($asset in $verifiedAssets) {
            $destination = Join-Path $dist "server\$($asset.Directory.Name)"
            New-Item -ItemType Directory -Force $destination | Out-Null
            Copy-Item -LiteralPath $asset.FullName -Destination $destination
        }
    } elseif (Test-Path $serverAssets -PathType Container) {
        Copy-Item -LiteralPath $serverAssets -Destination (Join-Path $dist 'server') -Recurse -Force
    }

    Copy-Item (Join-Path $root 'LICENSE') (Join-Path $dist 'LICENSE')
    Copy-Item (Join-Path $root 'THIRD-PARTY-NOTICES.md') (
        Join-Path $dist 'THIRD-PARTY-NOTICES.md'
    )
    $licenses = Join-Path $dist 'LICENSES'
    New-Item -ItemType Directory -Force $licenses | Out-Null
    Copy-Item (Join-Path $root 'apps\desktop\resources\fonts\LICENSE') (
        Join-Path $licenses 'CaskaydiaMono.txt'
    )
    Copy-Item (Join-Path $root 'vendor\conpty\1.25.261109001\LICENSE') (
        Join-Path $licenses 'conpty.txt'
    )
    Copy-Item (Join-Path $root 'vendor\libghostty-vt\1.0.1\x86_64-windows-gnu\LICENSE') (
        Join-Path $licenses 'libghostty-vt.txt'
    )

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
CobDeck.exe. Set COBDECK_STATE_DIR to choose another
directory.

Optional integrations:
  - local shell: PowerShell or cmd.exe
  - Git panel: git.exe on PATH
  - SSH workspaces require a matching server/<target>/cobdeck-server asset.

The executable is unsigned. Windows SmartScreen may warn when opening a newly
downloaded copy.
"@
    $notices += @"

This build uses the libghostty-vt terminal kernel.
libghostty-vt is MIT licensed; see LICENSES\libghostty-vt.txt.
"@
    Set-Content -Path (Join-Path $dist 'PORTABLE.txt') -Value $notices -Encoding utf8

    Compress-Archive -Path (Join-Path $dist '*') -DestinationPath $zip
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "version: $version"
    Write-Host "portable package: $zip"
    Write-Host "sha256: $hash"
}

if ($Run) {
    $runArgs = @('run', '-p', 'cobdeck', '--bin', 'cobdeck')
    if ($Release) { $runArgs += '--release' }
    $stateLabel = if ($env:COBDECK_STATE_DIR) {
        $env:COBDECK_STATE_DIR
    } else {
        $profileName = if ($Release) { 'release' } else { 'debug' }
        Join-Path $root "target\$profileName\.cobdeck"
    }
    Write-Host "state: $stateLabel"
    & cargo @runArgs
}
