# Shared helpers for the release packaging scripts.
#
# Dot-source it from a script in scripts\:
#   . (Join-Path $PSScriptRoot 'release-common.ps1')
#
# It only defines functions and the canonical server target list; it does not
# change the working directory or the environment.

# Remote SSH server targets embedded in the desktop package. The runtime looks
# up <exe dir>\server\<target>\cobdeck-server (see apps/desktop/src/remote_server.rs).
$CobDeckServerTargets = @(
    'x86_64-unknown-linux-musl',
    'aarch64-unknown-linux-musl',
    'x86_64-apple-darwin',
    'aarch64-apple-darwin'
)

function Get-CobDeckTargetDirectory([string]$Root) {
    if (-not $env:CARGO_TARGET_DIR) { return Join-Path $Root 'target' }
    if ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
        return [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR)
    }
    return [IO.Path]::GetFullPath((Join-Path $Root $env:CARGO_TARGET_DIR))
}

# Stage exactly the same signed bytes and ConPTY runtime for both distributions.
function Install-CobDeckLocalServer([string]$Root, [string]$Binary, [string]$Dist) {
    $version = Get-CobDeckVersion $Root
    $reported = & $Binary --version
    if ($LASTEXITCODE -ne 0 -or $reported -cne "cobdeck-server $version") {
        throw "local server version mismatch, expected $version, found $reported"
    }
    $dir = Join-Path $Dist "server\local\$version"
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $dest = Join-Path $dir 'cobdeck-server.exe'
    Copy-Item -LiteralPath $Binary -Destination $dest -Force
    $hash = (Get-FileHash -LiteralPath $Binary -Algorithm SHA256).Hash.ToLowerInvariant()
    if ((Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash -ne $hash) {
        throw "local server copy failed verification at $dest"
    }
    [IO.File]::WriteAllText("$dest.sha256", "$hash" + [Environment]::NewLine, [Text.Encoding]::ASCII)
    foreach ($name in @('conpty.dll', 'OpenConsole.exe')) {
        Copy-Item -LiteralPath (Join-Path $Root "vendor\conpty\1.25.261109001\x64\$name") -Destination (Join-Path $dir $name) -Force
    }
    Write-Host "local server $version sha256 $hash"
    return $dir
}

# Read [workspace.package] version from Cargo.toml. Both the portable package
# name and the installer version come from this single value.
function Get-CobDeckVersion([string]$Root) {
    $cargoToml = Join-Path $Root 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $cargoToml -PathType Leaf)) {
        throw "Cargo.toml not found: $cargoToml"
    }
    $content = [IO.File]::ReadAllText($cargoToml)
    $section = [regex]::Match(
        $content,
        '(?ms)^\[workspace\.package\][ \t]*\r?\n(?<body>.*?)(?=^\[|\z)'
    )
    if (-not $section.Success) {
        throw 'cannot find [workspace.package] in Cargo.toml.'
    }
    $versionMatch = [regex]::Match(
        $section.Groups['body'].Value,
        '(?m)^[ \t]*version[ \t]*=[ \t]*"(?<value>[^"\r\n]+)"'
    )
    if (-not $versionMatch.Success) {
        throw 'cannot read the workspace version from Cargo.toml [workspace.package].'
    }
    return $versionMatch.Groups['value'].Value
}

# Locate the directory that holds per-target cobdeck-server assets. An explicit
# -ServerAssetsDir wins; otherwise prefer the documented staging directory and
# fall back to the build-server.sh output directory under target\.
function Resolve-CobDeckServerAssetsDir([string]$Root, [string]$ServerAssetsDir = '') {
    if ($ServerAssetsDir) {
        if (-not (Test-Path -LiteralPath $ServerAssetsDir -PathType Container)) {
            throw "server assets directory not found: $ServerAssetsDir"
        }
        return (Resolve-Path -LiteralPath $ServerAssetsDir).Path
    }

    $candidates = @(
        (Join-Path $Root 'apps\desktop\resources\server'),
        (Join-Path (Get-CobDeckTargetDirectory $Root) 'server-assets'),
        (Join-Path $Root 'target\server-assets')
    )
    foreach ($candidate in $candidates) {
        if (-not (Test-Path -LiteralPath $candidate -PathType Container)) { continue }
        foreach ($target in $CobDeckServerTargets) {
            $binary = Join-Path (Join-Path $candidate $target) 'cobdeck-server'
            if (Test-Path -LiteralPath $binary -PathType Leaf) {
                return (Resolve-Path -LiteralPath $candidate).Path
            }
        }
    }
    throw ("server assets directory not found; pass -ServerAssetsDir <dir> or place " +
        "<target>\cobdeck-server under one of: " + ($candidates -join ', '))
}

# Return the known targets that actually have a server file in $AssetRoot.
# Unknown directories are ignored; present targets are still checksum- and
# architecture-verified by verify-server-assets.ps1.
function Get-CobDeckServerAssetTargets([string]$AssetRoot) {
    if (-not (Test-Path -LiteralPath $AssetRoot -PathType Container)) {
        throw "server assets directory not found: $AssetRoot"
    }
    $present = @()
    foreach ($target in $CobDeckServerTargets) {
        $binary = Join-Path (Join-Path $AssetRoot $target) 'cobdeck-server'
        if (Test-Path -LiteralPath $binary -PathType Leaf) {
            $present += $target
        }
    }
    if ($present.Count -eq 0) {
        throw ("no cobdeck-server assets found under $AssetRoot (expected " +
            ($CobDeckServerTargets -join ', ') + ")")
    }
    return $present
}

# Resolve, validate and describe the server assets to bundle. Every present
# target is verified strictly; missing targets are reported so local packages
# built with a subset of CI assets still work while stating what is absent.
function Get-CobDeckServerAssetSet([string]$Root, [string]$ServerAssetsDir = '') {
    $assetRoot = Resolve-CobDeckServerAssetsDir -Root $Root -ServerAssetsDir $ServerAssetsDir
    $targets = @(Get-CobDeckServerAssetTargets -AssetRoot $assetRoot)
    $missing = @($CobDeckServerTargets | Where-Object { $targets -notcontains $_ })
    if ($missing.Count -gt 0) {
        Write-Warning (("server assets missing for: {0}; SSH connections to those " +
            "platforms will fail until the package is rebuilt with them.") -f ($missing -join ', '))
    }

    $verify = Join-Path $PSScriptRoot 'verify-server-assets.ps1'
    $files = @(& $verify $assetRoot -Targets $targets -PassThru)
    if ($files.Count -ne $targets.Count) {
        throw "server asset verification returned $($files.Count) file(s) for $($targets.Count) target(s)"
    }

    return [pscustomobject]@{
        Root    = $assetRoot
        Targets = $targets
        Missing = $missing
        Files   = $files
    }
}

# Copy verified server binaries into <dist>\server\<target>\cobdeck-server.
function Copy-CobDeckServerAssets([string]$AssetRoot, [string[]]$Targets, [string]$Dist) {
    foreach ($target in $Targets) {
        $source = Join-Path (Join-Path $AssetRoot $target) 'cobdeck-server'
        $destinationDir = Join-Path (Join-Path $Dist 'server') $target
        New-Item -ItemType Directory -Force $destinationDir | Out-Null
        Copy-Item -LiteralPath $source -Destination (
            Join-Path $destinationDir 'cobdeck-server'
        ) -Force
    }
}
