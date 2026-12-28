# Installs WinFsp from Chocolatey and fails unless the pinned version is
# installed with a valid Navimatics signature.
#
# `choco install winfsp` exits 0 having installed nothing when the feed
# cannot serve the package ("Unable to find package 'winfsp'", "installed
# 0/0 packages"). The job then fails much later, in winfsp-sys's build
# script, with "WinFsp installation directory not found", which reads like a
# code problem (#49). This script retries a feed error, pins the package to
# one WinFsp release, then looks for WinFsp exactly where winfsp-sys does --
# the InstallDir value under HKLM\SOFTWARE\WOW6432Node\WinFsp or
# HKLM\SOFTWARE\WinFsp -- checks the version and Authenticode publisher, and
# fails the step itself when the headers are not there.
#
# Updating the pin: set $WinFspVersion to the newest full WinFsp release (the
# matching MSI file name and Chocolatey package version share it), update the
# published SHA256 noted below and the pin in installer/README.md, and let the
# Windows build job verify the installed version and signature.
$ErrorActionPreference = 'Continue'

$WinFspVersion = '2.2.26323'
# Published SHA256 of winfsp-2.2.26323.msi in github.com/winfsp/winfsp v2.2.
$WinFspMsiSha256 = '36ce01f9eedbbe6842b7fb4bedc79d7d4f71983e8aceb6877b46a07b331c7e19'

function Get-WinFspVersion {
    param([string]$Dir, $Props)
    $version = [string]$Props.Version
    if ($version) {
        return $version
    }
    # The WinFsp MSI writes InstallDir to the registry but not always a
    # Version value, so fall back to the version resource of the installed
    # WinFsp DLL (for example 2.2.26323.ada6de1).
    $dlls = @(Get-ChildItem -LiteralPath (Join-Path $Dir 'bin') -Filter 'winfsp-*.dll' -ErrorAction SilentlyContinue)
    foreach ($dll in $dlls) {
        $info = $dll.VersionInfo
        $fileVersion = if ($info.FileVersion) { $info.FileVersion } else { $info.ProductVersion }
        if ($fileVersion) {
            return ([string]$fileVersion).Trim()
        }
    }
    return ''
}

function Find-WinFsp {
    foreach ($key in 'HKLM:\SOFTWARE\WOW6432Node\WinFsp', 'HKLM:\SOFTWARE\WinFsp') {
        $props = Get-ItemProperty -Path $key -ErrorAction SilentlyContinue
        $dir = $props.InstallDir
        if ($dir -and (Test-Path -LiteralPath (Join-Path $dir 'inc\winfsp\winfsp.h'))) {
            $version = Get-WinFspVersion -Dir $dir -Props $props
            return @{ Dir = $dir; Version = $version; Key = $key }
        }
    }
    return $null
}

function Test-WinFspPublisher {
    param([string]$Dir)
    $bin = Join-Path $Dir 'bin'
    $dlls = @(Get-ChildItem -LiteralPath $bin -Filter 'winfsp-*.dll' -ErrorAction SilentlyContinue)
    if ($dlls.Count -eq 0) {
        return $false
    }
    foreach ($dll in $dlls) {
        $sig = Get-AuthenticodeSignature -LiteralPath $dll.FullName
        $subject = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '' }
        $publisher = $null
        if ($subject -match '(?:^|,)\s*O=(?:"([^"]*)"|([^,]*))') {
            $publisher = if ($Matches[1]) { $Matches[1] } else { $Matches[2].Trim() }
        }
        if ($sig.Status -ne 'Valid' -or $publisher -cne 'NAVIMATICS LLC') {
            Write-Host "WinFsp signature for $($dll.Name): $($sig.Status), publisher '$publisher'"
            return $false
        }
    }
    return $true
}

$attempts = 4
for ($attempt = 1; $attempt -le $attempts; $attempt++) {
    choco install winfsp --version $WinFspVersion --yes --no-progress
    $status = $LASTEXITCODE
    $found = Find-WinFsp
    if ($status -eq 0 -and $found) {
        $version = [string]$found.Version
        $header = Join-Path $found.Dir 'inc\winfsp\winfsp.h'
        if ($version -notlike "$WinFspVersion*") {
            Write-Host "attempt $attempt of ${attempts}: installed WinFsp version is '$version', expected $WinFspVersion"
        } elseif (-not (Test-WinFspPublisher -Dir $found.Dir)) {
            Write-Host "attempt $attempt of ${attempts}: WinFsp publisher or signature check failed at $($found.Dir)"
        } elseif (-not (Test-Path -LiteralPath $header)) {
            Write-Host "attempt $attempt of ${attempts}: WinFsp header is missing at $header"
        } else {
            Write-Host "WinFsp $version is installed at $($found.Dir), signed by NAVIMATICS LLC"
            exit 0
        }
    } else {
        Write-Host "attempt $attempt of ${attempts}: choco exited $status and WinFsp's headers were not found"
    }
    if ($attempt -lt $attempts) {
        Start-Sleep -Seconds (15 * $attempt)
    }
}

Write-Host "::error::WinFsp $WinFspVersion is not installed after $attempts attempts; the Chocolatey feed may be failing to serve it or the installed package failed verification"
exit 1
