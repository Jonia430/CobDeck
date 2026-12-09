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

# A machine with no system-wide Rust can keep a portable toolchain beside the
# repository (cargo + rustup homes and a w64devkit MinGW under .tooling\, the
# layout .tooling\cob-build.ps1 sets up). It is used only when rustc is still
# missing, so a normal install always wins.
if (-not (Get-Command rustc -ErrorAction SilentlyContinue)) {
    $portableCargo = Join-Path $root '.tooling\cargo'
    $portableMingw = Join-Path $root '.tooling\mingw\w64devkit'
    if (Test-Path (Join-Path $portableCargo 'bin\rustc.exe')) {
        $env:CARGO_HOME = $portableCargo
        $env:RUSTUP_HOME = Join-Path $root '.tooling\rustup'
        if (-not $env:MINGW_PREFIX -and (Test-Path (Join-Path $portableMingw 'bin\gcc.exe'))) {
            $env:MINGW_PREFIX = $portableMingw
        }
        $env:PATH = (Join-Path $portableCargo 'bin') + ';' + (Join-Path $portableMingw 'bin') + ';' + $env:PATH
    }
}
if (-not (Get-Command rustc -ErrorAction SilentlyContinue)) {
    throw "rustc not found. Install Rust and make sure %USERPROFILE%\.cargo\bin is available, or keep a portable toolchain in .tooling\ (see .tooling\cob-build.ps1)."
}

function Find-MinGW {
    $candidates = @(
        $env:MINGW_PREFIX,
        $(if ($env:MSYS2_LOCATION) { Join-Path $env:MSYS2_LOCATION 'mingw64' }),
        'C:\msys64\mingw64',
        (Join-Path $env:USERPROFILE '.local\msys2\mingw64')
    ) | Where-Object { $_ }

    foreach ($candidate in $candidates) {
        if (Test-Path (Join-Path $candidate 'bin\gcc.exe')) {
            return (Resolve-Path $candidate).Path
        }
    }
    $gcc = Get-Command gcc.exe -ErrorAction SilentlyContinue
    if ($gcc) {
        return (Split-Path -Parent (Split-Path -Parent $gcc.Source))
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

# GPUI embeds HLSL bytecode in release builds and shells out to fxc.exe.
# Use the Windows SDK compiler when it is installed; otherwise build the small
# d3dcompiler_47.dll shim in scripts/fxc-shim.rs so a clean machine needs no
# Visual Studio or Windows SDK to produce a relocatable release exe.
$fxcShimSource = Join-Path $PSScriptRoot 'fxc-shim.rs'
$fxcShim = Join-Path $root 'target\tools\fxc.exe'
$fxcReady = $false

if ($env:GPUI_FXC_PATH -and (Test-Path $env:GPUI_FXC_PATH)) {
    $fxcReady = $true
} else {
    $sdkFxc = Get-Command fxc.exe -ErrorAction SilentlyContinue
    if ($sdkFxc) {
        $env:GPUI_FXC_PATH = $sdkFxc.Source
        $fxcReady = $true
    }
}

if (-not $fxcReady) {
    $fxcStamp = "$fxcShim.sha256"
    $sourceHash = (Get-FileHash $fxcShimSource -Algorithm SHA256).Hash
    $needsBuild = -not (Test-Path $fxcShim) -or -not (Test-Path $fxcStamp)
    if (-not $needsBuild) {
        $needsBuild = (Get-Content $fxcStamp -Raw).Trim() -ne $sourceHash
    }

    if ($needsBuild) {
        New-Item -ItemType Directory -Force (Split-Path -Parent $fxcShim) | Out-Null
        $rustcArgs = @('--edition', '2024', '-O', $fxcShimSource, '-o', $fxcShim)
        # Match .cargo/config.toml so the shim links with rust-lld, not gcc.
        if ($isGnu) { $rustcArgs += @('-C', 'linker=rust-lld') }
        Write-Host 'building target\tools\fxc.exe (GPUI shader compiler shim)'
        & rustc @rustcArgs
        if ($LASTEXITCODE -ne 0) {
            Remove-Item -Force $fxcShim -ErrorAction SilentlyContinue
            Write-Warning 'could not build the GPUI fxc shim; release builds will fail until fxc.exe or GPUI_FXC_PATH is available.'
        } else {
            Set-Content -Path $fxcStamp -Value $sourceHash -Encoding ascii
        }
    }

    if (Test-Path $fxcShim) {
        $env:GPUI_FXC_PATH = $fxcShim
    }
}

if ($env:GPUI_FXC_PATH) {
    Write-Host "GPUI shader compiler: $env:GPUI_FXC_PATH"
}

# cc-rs sometimes cannot create files in the per-user Temp directory on
# locked-down Windows accounts. Keep compiler temporaries inside the project.
$tmp = Join-Path $root 'target\tmp'
New-Item -ItemType Directory -Force $tmp | Out-Null
$env:TEMP = $tmp
$env:TMP = $tmp
$env:TMPDIR = $tmp

# Stage the vendored ConPTY runtime next to a CobDeck binary. portable-pty
# loads a `conpty.dll` beside the executable in preference to the inbox
# kernel32 host; the inbox host does not forward cursor moves made while the
# program has hidden the cursor, which leaves the IME composition anchored at
# the wrong cell in agent TUIs (see vendor/conpty/README.md).
function Install-ConPtyRuntime([string]$TargetDir) {
    $conptyVersion = '1.25.261109001'
    $arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
    $source = Join-Path $root "vendor\conpty\$conptyVersion\$arch"
    if (-not (Test-Path $source)) {
        Write-Warning "no vendored ConPTY runtime for $arch; the inbox one will be used."
        return
    }
    New-Item -ItemType Directory -Force $TargetDir | Out-Null
    foreach ($name in @('conpty.dll', 'OpenConsole.exe')) {
        Copy-Item (Join-Path $source $name) (Join-Path $TargetDir $name) -Force
    }
}

# Catch a Cargo-manifest regression even though the wrapper scripts also set
# COBDECK_TERM_BACKEND explicitly. Plain `cargo build/test/run` relies on these
# package defaults, so CI and local wrappers must prove they still select
# Ghostty before running the backend-specific tests.
function Assert-GhosttyCargoDefault {
    $metadataJson = & cargo metadata --format-version 1 --no-deps
    if ($LASTEXITCODE -ne 0) {
        throw 'cargo metadata failed while checking terminal backend defaults'
    }
    $metadata = $metadataJson | ConvertFrom-Json
    foreach ($name in @('cob-term', 'cob-session')) {
        $package = $metadata.packages | Where-Object { $_.name -eq $name } | Select-Object -First 1
        if (-not $package) {
            throw "cargo metadata did not contain $name"
        }
        $defaultFeatures = @($package.features.default)
        if ($defaultFeatures -notcontains 'vt-ghostty') {
            throw "$name no longer defaults to vt-ghostty; plain cargo builds would silently select the legacy backend"
        }
    }
}
