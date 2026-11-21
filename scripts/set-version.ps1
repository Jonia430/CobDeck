# Update the CobDeck workspace version.
#
#   .\scripts\set-version.ps1 0.1.5
#   .\scripts\set-version.ps1 0.2.0-rc.1
#
# The workspace version in Cargo.toml is the single source of truth. Cargo
# refreshes the workspace package entries in Cargo.lock after the edit.

param(
    [Parameter(Mandatory, Position = 0)]
    [string]$Version
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$cargoToml = Join-Path $root 'Cargo.toml'

$semverPattern = '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$'
if ($Version -notmatch $semverPattern) {
    throw "invalid version '$Version'; expected a SemVer value such as 1.2.3 or 1.2.3-rc.1"
}

$cargoCommand = Get-Command cargo.exe -ErrorAction SilentlyContinue
$cargo = if ($cargoCommand) { $cargoCommand.Source } else { $null }
if (-not $cargo) {
    $candidates = @(
        (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'),
        (Join-Path $root '.tooling\cargo\bin\cargo.exe')
    )
    $cargoPath = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($cargoPath) {
        $cargo = $cargoPath
    }
}
if (-not $cargo) {
    throw 'cargo.exe was not found; install Rust or keep a portable toolchain under .tooling\cargo.'
}

$original = [IO.File]::ReadAllText($cargoToml)
$section = [regex]::Match(
    $original,
    '(?ms)^\[workspace\.package\][ \t]*\r?\n(?<body>.*?)(?=^\[|\z)'
)
if (-not $section.Success) {
    throw 'cannot find [workspace.package] in Cargo.toml'
}

$versionMatch = [regex]::Match(
    $section.Groups['body'].Value,
    '(?m)^[ \t]*version[ \t]*=[ \t]*"(?<value>[^"\r\n]+)"'
)
if (-not $versionMatch.Success) {
    throw 'cannot find version in [workspace.package] in Cargo.toml'
}
if ($versionMatch.NextMatch().Success) {
    throw 'found multiple version entries in [workspace.package] in Cargo.toml'
}

$current = $versionMatch.Groups['value'].Value
$valueGroup = $versionMatch.Groups['value']
$valueStart = $section.Groups['body'].Index + $valueGroup.Index
$updated = $original.Remove($valueStart, $valueGroup.Length).Insert(
    $valueStart,
    $Version
)

$changed = $current -ne $Version
try {
    if ($changed) {
        [IO.File]::WriteAllText($cargoToml, $updated, [Text.UTF8Encoding]::new($false))
    }

    Write-Host "CobDeck version: $current -> $Version"
    & $cargo update --workspace --offline
    if ($LASTEXITCODE -ne 0) {
        throw "cargo update failed with exit code $LASTEXITCODE"
    }
} catch {
    if ($changed) {
        [IO.File]::WriteAllText($cargoToml, $original, [Text.UTF8Encoding]::new($false))
    }
    throw
}

Write-Host 'Cargo.toml and Cargo.lock are up to date.'
