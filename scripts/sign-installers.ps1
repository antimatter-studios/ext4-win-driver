# scripts/sign-installers.ps1 — Authenticode-sign every file in `-Path`,
# or say why it cannot.
#
# Microsoft's installer scan treats an unsigned installer that installs a Windows
# service and chains another driver installer as a file nobody stands behind: the
# v0.3.1 submission passed every manifest check and was then blocked by that
# scan. Signing with a trusted certificate is what makes the publisher known.
#
# The certificate is a `.pfx`, base64 in SIGNING_CERTIFICATE_BASE64 with its
# password in SIGNING_CERTIFICATE_PASSWORD. Neither is in this repository. When
# they are absent this script prints one notice and exits 0: a release is not
# failed for a signing identity nobody configured yet, and an unsigned build is
# still a build. `signtool` is part of the Windows SDK on the runner; the WiX
# Burn bundle is signed as one file, after the MSI that it carries.
param(
    [Parameter(Mandatory = $true)]
    [string]$Path
)

$ErrorActionPreference = 'Stop'

if (-not $env:SIGNING_CERTIFICATE_BASE64) {
    Write-Host "::notice::SIGNING_CERTIFICATE_BASE64 is not set, so '$Path' is not Authenticode-signed. Add the code-signing certificate secrets to sign every release."
    exit 0
}

$pfx = Join-Path $env:RUNNER_TEMP 'codesign.pfx'
[IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:SIGNING_CERTIFICATE_BASE64))

$signtool = Get-ChildItem `
    (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin\*\x64\signtool.exe') `
    -ErrorAction Stop |
    Sort-Object FullName -Descending |
    Select-Object -First 1
Write-Host "signing with $($signtool.FullName)"

$signed = 0
foreach ($file in Get-ChildItem $Path) {
    if ($file.PSIsContainer) {
        continue
    }
    & $signtool.FullName sign /fd sha256 /td sha256 /tr 'http://timestamp.digicert.com' `
        /f $pfx /p $env:SIGNING_CERTIFICATE_PASSWORD $file.FullName
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed for $($file.FullName)"
    }
    $sig = Get-AuthenticodeSignature $file.FullName
    Write-Host "$($file.Name): $($sig.Status)"
    if ($sig.Status -ne 'Valid') {
        throw "$($file.Name) is not Authenticode-signed ($($sig.Status))"
    }
    $signed++
}

Remove-Item -Force $pfx
Write-Host "signed $signed file(s) under $Path"
