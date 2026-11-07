# Sign the CobDeck executable.
#
#   .\scripts\sign.ps1 -SelfSigned                     # development certificate
#   .\scripts\sign.ps1 -Pfx .\certs\cobdeck.pfx        # CA-issued certificate
#   .\scripts\sign.ps1 -Path target\debug\cobdeck.exe
#
# A signature only says who built the file and that it was not modified
# afterwards. SmartScreen reputation is a separate system: it credits only
# certificates chaining to a publicly trusted CA (EV certificates build
# reputation fastest), so a self-signed certificate still shows "Windows
# protected your PC". On a development machine, the only ways to skip that
# prompt are turning off "Check apps and files" in Windows Security, or
# starting the binary from a terminal (that path does not go through Explorer).

param(
    [string]$Path,
    [string]$Pfx,
    [securestring]$PfxPassword,
    [string]$TimestampServer = 'http://timestamp.digicert.com',
    [switch]$SelfSigned
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Product identity in one place. Override both variables when the brand in
# `cob-brand` changes instead of editing every path and certificate subject.
$BrandSlug = if ($env:COBDECK_BRAND_SLUG) { $env:COBDECK_BRAND_SLUG } else { 'cobdeck' }
$BrandName = if ($env:COBDECK_BRAND_NAME) { $env:COBDECK_BRAND_NAME } else { 'CobDeck' }
if (-not $Path) {
    $Path = Join-Path 'target\release' "$BrandSlug.exe"
}

if (-not (Test-Path $Path)) {
    throw "executable not found: $Path"
}

$imported = $null
# Only a certificate this run added to the store may be removed again. A PFX
# whose certificate was already installed belongs to the user; deleting it
# would destroy their signing identity.
$removeImported = $false
try {
    if ($Pfx) {
        if (-not (Test-Path $Pfx)) {
            throw "certificate not found: $Pfx"
        }
        if (-not $PfxPassword) {
            $PfxPassword = Read-Host -AsSecureString "PFX password"
        }
        $existingThumbprints = @(Get-ChildItem Cert:\CurrentUser\My |
            ForEach-Object { $_.Thumbprint })
        $imported = Import-PfxCertificate -FilePath $Pfx -Password $PfxPassword `
            -CertStoreLocation Cert:\CurrentUser\My
        if ($existingThumbprints -notcontains $imported.Thumbprint) {
            $removeImported = $true
        }
        $cert = $imported
    } else {
        $cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
            Where-Object { $_.HasPrivateKey } |
            Sort-Object NotAfter -Descending |
            Select-Object -First 1
        if (-not $cert -and $SelfSigned) {
            $cert = New-SelfSignedCertificate -Type CodeSigningCert `
                -Subject "CN=$BrandName Dev" `
                -CertStoreLocation Cert:\CurrentUser\My `
                -NotAfter (Get-Date).AddYears(3) `
                -KeyUsage DigitalSignature
            Write-Host "created self-signed certificate $($cert.Thumbprint)"
        }
        if (-not $cert) {
            throw 'no code-signing certificate: pass -Pfx <file> (CA-issued) or -SelfSigned (development only).'
        }
    }

    try {
        Set-AuthenticodeSignature -FilePath $Path -Certificate $cert -HashAlgorithm SHA256 `
            -TimestampServer $TimestampServer | Out-Null
    } catch {
        Write-Warning "timestamp server failed ($($_.Exception.Message)); signing without one"
        Set-AuthenticodeSignature -FilePath $Path -Certificate $cert -HashAlgorithm SHA256 | Out-Null
    }

    $result = Get-AuthenticodeSignature $Path
    Write-Host "signed : $Path"
    Write-Host "status : $($result.Status)"
    Write-Host "signer : $($result.SignerCertificate.Subject)"
    if ($result.Status -ne 'Valid') {
        Write-Warning "this machine does not trust the certificate yet; add it to 'Trusted Root Certification Authorities' and 'Trusted Publishers' to change the status."
    }
} finally {
    if ($removeImported) {
        Remove-Item "Cert:\CurrentUser\My\$($imported.Thumbprint)" -Force -ErrorAction SilentlyContinue
    }
}
