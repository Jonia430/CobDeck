# Assert that the kernel crates never depend on the display layer.
#
# cob-term-core / cob-session / cob-ssh / cob-git must stay display-agnostic: colours
# reach them only as the plain `Palette` data type, never through `gpui` or the
# theme model. If one of those crates grows such a dependency, UI concerns have
# leaked back into the kernel, so this check fails the run.
#
# Usage: powershell -ExecutionPolicy Bypass -File ./scripts/check-layers.ps1

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Allow running this check on its own as well as from test.ps1, which already
# prepares the toolchain.
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ((Test-Path (Join-Path $cargoBin 'cargo.exe')) -and ($env:PATH -notlike "*$cargoBin*")) {
    $env:PATH = $cargoBin + ';' + $env:PATH
}

# Each entry: the package whose closure is inspected, and the names that must
# not appear anywhere in it.
$checks = @(
    @{ Package = 'cob-term-core'; Forbidden = @('gpui', 'cob-theme') },
    @{ Package = 'cob-session'; Forbidden = @('gpui', 'cob-theme') },
    @{ Package = 'cob-ssh'; Forbidden = @('gpui', 'cob-theme') },
    @{ Package = 'cob-git'; Forbidden = @('gpui', 'cob-theme') },
    # Display data must stay render-free and may not depend back on the
    # settings/session layers it feeds.
    @{ Package = 'cob-theme'; Forbidden = @('gpui', 'cob-config', 'cob-session', 'cob-ssh', 'cob-git') }
)

$metadata = cargo metadata --format-version 1 --quiet | ConvertFrom-Json

$nameById = @{}
$idByName = @{}
foreach ($package in $metadata.packages) {
    $nameById[$package.id] = $package.name
    $idByName[$package.name] = $package.id
}

$depsById = @{}
foreach ($node in $metadata.resolve.nodes) {
    $depsById[$node.id] = @($node.dependencies)
}

$failed = $false
foreach ($check in $checks) {
    $package = $check.Package
    $forbidden = $check.Forbidden
    if (-not $idByName.ContainsKey($package)) {
        Write-Host "check-layers: workspace package '$package' not found" -ForegroundColor Red
        $failed = $true
        continue
    }

    $seen = New-Object 'System.Collections.Generic.HashSet[string]'
    $queue = New-Object 'System.Collections.Generic.Queue[string]'
    $queue.Enqueue($idByName[$package])
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        if (-not $seen.Add($id)) { continue }
        foreach ($dep in $depsById[$id]) {
            $depName = $nameById[$dep]
            if (-not $depName) {
                Write-Host "check-layers: unknown dependency '$dep' of '$($nameById[$id])'" -ForegroundColor Red
                $failed = $true
                continue
            }
            if ($forbidden -contains $depName) {
                Write-Host "check-layers: $package must not depend on $depName (reached via $($nameById[$id]))" -ForegroundColor Red
                $failed = $true
            }
            $queue.Enqueue($dep)
        }
    }
}

if ($failed) { exit 1 }

Write-Host "check-layers: OK (kernel stays display-agnostic; cob-theme stays render-free)" -ForegroundColor Green
exit 0
