# Build CobDeck on Windows with the Rust GNU + MinGW toolchain.
#
#   .\scripts\build.ps1                   # debug build
#   .\scripts\build.ps1 -Release          # self-contained release exe
#   .\scripts\build.ps1 -Release -Package # portable directory + zip
#   .\scripts\build.ps1 -Run              # build and launch
#   .\scripts\build.ps1 -Release -Sign    # build, then sign the exe
#
# Build the desktop and its local cobdeck-server as a matched pair.
#
# -Release embeds GPUI's HLSL bytecode at build time. The resulting
# target\<profile>\cobdeck.exe has no dependency on this machine's Cargo
# registry or Windows SDK. -Package verifies its imports and writes
# target\dist\CobDeck-win64-<version>\CobDeck.exe plus a zip. The version
# comes from [workspace.package] in Cargo.toml.
#
# -Package also bundles the remote cobdeck-server binaries at
# server\<target>\cobdeck-server beside CobDeck.exe. Server assets are looked
# up in -ServerAssetsDir, then apps\desktop\resources\server, then
# target\server-assets (the output of scripts/build-server.sh and the CI
# artifact). Every target present in the chosen bundle is checksum- and
# architecture-verified; missing targets are reported as a warning.
#
param(
    [switch]$Release,
    [switch]$Run,
    [switch]$Sign,
    [switch]$SelfSigned,
    [switch]$Package,
    # Unpacked cobdeck-server-assets CI artifact or build-server.sh output.
    [string]$ServerAssetsDir
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
. (Join-Path $PSScriptRoot 'release-common.ps1')
Set-Location $root

if ($Package -and -not $Release) {
    throw '-Package requires -Release.'
}
if ($ServerAssetsDir -and -not $Package) {
    throw '-ServerAssetsDir requires -Package.'
}
if ($Release -and (-not $env:GPUI_FXC_PATH -or -not (Test-Path $env:GPUI_FXC_PATH))) {
    throw 'release builds need fxc.exe or the fxc shim at target\tools\fxc.exe. Run .\scripts\build.ps1 -Release again after fixing the shim build.'
}

$serverAssets = $null
if ($Package) {
    # Validate assets before the long cargo build so a bad bundle fails fast.
    $serverAssets = Get-CobDeckServerAssetSet -Root $root -ServerAssetsDir $ServerAssetsDir
    $version = Get-CobDeckVersion $root
}

$profileName = if ($Release) { 'release' } else { 'debug' }
$targetDir = Get-CobDeckTargetDirectory $root
$exeDir = Join-Path $targetDir $profileName
$localServer = Join-Path $exeDir 'cobdeck-server.exe'
$binary = Join-Path $exeDir 'cobdeck.exe'

$cargoArgs = @('build', '-p', 'cobdeck', '-p', 'cobdeck-server', '--bins')
if ($Release) { $cargoArgs += '--release' }

Write-Host "cargo $($cargoArgs -join ' ')"
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# portable-pty prefers a conpty.dll beside the executable; keep the vendored
# runtime next to the binary this script produced.
Install-ConPtyRuntime $exeDir

if ($Sign) {
    foreach ($program in @($binary, $localServer)) {
        $signArgs = @{ Path = $program }
        if ($SelfSigned) { $signArgs.SelfSigned = $true }
        & (Join-Path $PSScriptRoot 'sign.ps1') @signArgs
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
}

if ($Package) {
    $distRoot = Join-Path $targetDir 'dist'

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

    foreach ($program in @($binary, $localServer)) {
        & (Join-Path $PSScriptRoot 'verify-portable.ps1') -Exe $program -Objdump $objdump
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist -Recurse -Force }
    if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
    New-Item -ItemType Directory -Force $dist | Out-Null
    Copy-Item -LiteralPath $binary -Destination (Join-Path $dist 'CobDeck.exe')

    # The vendored ConPTY host runs beside the exe; without it the inbox host
    # drops hidden-cursor moves and agent TUIs lose their IME anchor.
    $conptySource = Join-Path $root 'vendor\conpty\1.25.261109001\x64'
    foreach ($name in @('conpty.dll', 'OpenConsole.exe')) {
        Copy-Item -LiteralPath (Join-Path $conptySource $name) -Destination (
            Join-Path $dist $name
        )
    }

    $null = Install-CobDeckLocalServer -Root $root -Binary $localServer -Dist $dist

    # Remote server assets must sit in server\<target>\cobdeck-server under the
    # executable directory, matching the runtime lookup in remote_server.rs.
    Copy-CobDeckServerAssets -AssetRoot $serverAssets.Root -Targets $serverAssets.Targets -Dist $dist

    Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination (Join-Path $dist 'LICENSE')
    Copy-Item -LiteralPath (Join-Path $root 'THIRD-PARTY-NOTICES.md') -Destination (
        Join-Path $dist 'THIRD-PARTY-NOTICES.md'
    )
    $licenses = Join-Path $dist 'LICENSES'
    New-Item -ItemType Directory -Force $licenses | Out-Null
    Copy-Item -LiteralPath (Join-Path $root 'apps\desktop\resources\fonts\LICENSE') -Destination (
        Join-Path $licenses 'CaskaydiaMono.txt'
    )
    Copy-Item -LiteralPath (Join-Path $root 'vendor\conpty\1.25.261109001\LICENSE') -Destination (
        Join-Path $licenses 'conpty.txt'
    )
    Copy-Item -LiteralPath (
        Join-Path $root 'vendor\libghostty-vt\1.0.1\x86_64-windows-gnu\LICENSE'
    ) -Destination (Join-Path $licenses 'libghostty-vt.txt')

    $bundledServerTargets = $serverAssets.Targets -join ', '
    $serverNotes = "Bundled server targets: $bundledServerTargets"
    if ($serverAssets.Missing.Count -gt 0) {
        $serverNotes += "`nMissing server targets: $($serverAssets.Missing -join ', ')"
    }

    $notices = @"
CobDeck $version for Windows x64
================================

Requirements: Windows 10/11 x64 with a Direct3D 11 capable GPU.

Run CobDeck.exe in the extracted directory. Keep server/local/$version/
together with its checksum, conpty.dll and OpenConsole.exe. The desktop starts
this local server automatically when opening a local window. Keep the rest
of the directory intact for SSH workspaces.

Settings, workspaces, SSH profiles and logs are stored in `.cobdeck` beside
CobDeck.exe. Set COBDECK_STATE_DIR to choose another
directory.

Optional integrations:
  - local shell: PowerShell or cmd.exe
  - Git panel: git.exe on PATH
  - SSH workspaces use server/<target>/cobdeck-server beside CobDeck.exe.
$serverNotes

The executable is unsigned. Windows SmartScreen may warn when opening a newly
downloaded copy.

This build uses the libghostty-vt terminal kernel.
libghostty-vt is MIT licensed; see LICENSES\libghostty-vt.txt.
"@
    [IO.File]::WriteAllText(
        (Join-Path $dist 'PORTABLE.txt'),
        $notices,
        [Text.UTF8Encoding]::new($false)
    )

    Compress-Archive -Path (Join-Path $dist '*') -DestinationPath $zip
    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "version: $version"
    Write-Host "server assets: $bundledServerTargets"
    Write-Host "portable package: $zip"
    Write-Host "sha256: $hash"
}

if ($Run) {
    $runArgs = @('run', '-p', 'cobdeck', '--bin', 'cobdeck')
    if ($Release) { $runArgs += '--release' }
    $stateLabel = if ($env:COBDECK_STATE_DIR) {
        $env:COBDECK_STATE_DIR
    } else {
        Join-Path $exeDir '.cobdeck'
    }
    Write-Host "state: $stateLabel"
    & cargo @runArgs
}
