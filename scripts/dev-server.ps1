# Invoked in a child PowerShell to isolate the cross compiler environment.
param([ValidateSet('debug','release')][string]$ProfileName = 'debug')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'env.ps1')
. (Join-Path $PSScriptRoot 'release-common.ps1')
Set-Location $root
$targetDir = Get-CobDeckTargetDirectory $root
if ($env:COBDECK_SERVER_ASSETS_DIR) { return }
$installed = rustup target list --installed
foreach ($arch in 'x86_64','aarch64') {
    $env:COBDECK_GHOSTTY_LIB_DIR="$root\target\ghostty-build\install-$arch\lib"
    $target="$arch-unknown-linux-musl"
    $cc="$root\target\tools\zigcc\zigcc-$arch.exe"
    if ($target -notin $installed -or !(Test-Path $cc) -or
        !(Test-Path "$env:COBDECK_GHOSTTY_LIB_DIR\libghostty-vt.a")) {
        Write-Warning "Cannot rebuild $target. SSH needs matching Server assets via COBDECK_SERVER_ASSETS_DIR."
        continue
    }
    [Environment]::SetEnvironmentVariable('CC_'+$target.Replace('-','_'),$cc)
    [Environment]::SetEnvironmentVariable('CARGO_TARGET_'+$target.ToUpper().Replace('-','_')+'_LINKER','rust-lld')
    $env:ZIG_GLOBAL_CACHE_DIR="$root\target\zig-global-cache"
    cargo build --release --locked -p cobdeck-server --target $target
    if ($LASTEXITCODE) { throw "Server build failed for $target" }
    $binary = "$targetDir\$target\release\cobdeck-server"
    $hash = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
    foreach ($dir in "$targetDir\server-assets\$target","$targetDir\$ProfileName\server\$target") {
        New-Item -ItemType Directory -Force $dir | Out-Null
        $dest = Join-Path $dir 'cobdeck-server'
        if (!(Test-Path $dest) -or (Get-FileHash -LiteralPath $dest).Hash -ne $hash) {
            Copy-Item -LiteralPath $binary -Destination $dest -Force
        }
        Set-Content -LiteralPath "$dir\SHA256SUMS" -Value "$hash  cobdeck-server" -Encoding ascii
    }
}
