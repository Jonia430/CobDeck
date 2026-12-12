# Verify that a CobDeck release exe only imports DLLs shipped by Windows.
#
#   .\scripts\verify-portable.ps1 -Exe target\release\cobdeck-v1.exe
#
# `build.ps1 -Release -Package` runs this before zipping. The allowlist keeps
# the "copy the exe to a clean machine" promise honest: a future dependency
# that pulls in libgcc_s_seh-1.dll, libstdc++-6.dll, VCRUNTIME140.dll or a
# build-machine path fails the package step instead of shipping.

param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,
    [string]$Objdump = ''
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path $Exe)) {
    throw "exe not found: $Exe"
}

if (-not $Objdump) {
    $command = Get-Command objdump -ErrorAction SilentlyContinue
    if (-not $command) {
        throw 'objdump.exe not found. Pass -Objdump or install MinGW binutils.'
    }
    $Objdump = $command.Source
}

$output = & $Objdump -p $Exe 2>&1
if ($LASTEXITCODE -ne 0) {
    throw "objdump failed for $Exe"
}

$imports = @(
    $output |
        Select-String -Pattern 'DLL Name:\s*(\S+)' |
        ForEach-Object { $_.Matches[0].Groups[1].Value.ToLowerInvariant() } |
        Sort-Object -Unique
)

$allowedExact = @(
    'advapi32.dll',
    'bcrypt.dll',
    'bcryptprimitives.dll',
    'combase.dll',
    'comctl32.dll',
    'crypt32.dll',
    'd3d11.dll',
    'd3dcompiler_47.dll',
    'dcomp.dll',
    'dwmapi.dll',
    'dwrite.dll',
    'dxgi.dll',
    'gdi32.dll',
    'gdiplus.dll',
    'icuuc.dll',
    'imm32.dll',
    'kernel32.dll',
    'msvcrt.dll',
    'ntdll.dll',
    'ole32.dll',
    'oleaut32.dll',
    'secur32.dll',
    'shell32.dll',
    'uiautomationcore.dll',
    'user32.dll',
    'userenv.dll',
    'winmm.dll',
    'ws2_32.dll'
)

$bad = @(
    $imports | Where-Object {
        $name = $_
        ($allowedExact -notcontains $name) -and ($name -notmatch '^api-ms-win-[a-z0-9-]+\.dll$')
    }
)

if ($bad.Count -gt 0) {
    Write-Host 'non-system imports (the exe is not portable):'
    $bad | ForEach-Object { Write-Host "  $_" }
    exit 1
}

# A release built with debug assertions embeds GPUI's compile-time shader path
# and tries to read it from the build machine. Keep that regression out of a
# package even though the import table alone would look clean.
$bytes = [System.IO.File]::ReadAllBytes($Exe)
$ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
foreach ($needle in @('src/platform/windows/shaders.hlsl', 'src\platform\windows\shaders.hlsl')) {
    if ($ascii.Contains($needle)) {
        Write-Host "build-machine shader path leaked into the exe: $needle"
        exit 1
    }
}

Write-Host "portable exe: $Exe"
Write-Host "imports ($($imports.Count)): $($imports -join ', ')"
