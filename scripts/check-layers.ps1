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
    # Workspace operations travel through Server. Only bootstrap needs SFTP.
    @{ Package = 'cobdeck'; Forbidden = @('cob-remote', 'cob-server-core', 'cobdeck-server') },
    @{ Package = 'cob-server-core'; Forbidden = @('gpui', 'cob-theme', 'cob-remote', 'cob-ssh') },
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

# Guard direct calls as well as dependencies. cob-ssh remains available
# to the desktop for authentication, connection state and disconnection.
$forbiddenDesktopCalls = @(
    '\b(cob_server_core|NativeWorkspace|(?<!RuntimeRole::)SessionHost)\b',
    '\b(create_embedded|sync_embedded|spawn_local)\s*\(',
    '\.\s*(sftp|open_shell|open_exec_stream|exec(_cancellable|_unbounded|_with_stdin)?)\s*\(',
    '\.\s*(probe_agent(_version)?|probe_processes(_for_shell)?|probe_shell_cwd|shell_cwd_for_pid)\s*\(',
    '\bcob_ssh\s*::\s*connect(_session)?\s*\('
)
foreach ($file in Get-ChildItem -Path 'apps/desktop/src' -Recurse -File -Filter '*.rs') {
    $source = (Get-Content -LiteralPath $file.FullName -Raw) -replace '(?m)^\s*//[^\n]*', ''
    foreach ($pattern in $forbiddenDesktopCalls) {
        if ($source -cmatch $pattern) {
            Write-Host "check-layers: direct host operation '$($Matches[0])' in $($file.FullName)" -ForegroundColor Red
            $failed = $true
        }
    }
}

if ($failed) { exit 1 }

Write-Host "check-layers: OK (kernel stays display-agnostic; cob-theme stays render-free; desktop uses Server for local and SSH operations)" -ForegroundColor Green
exit 0
