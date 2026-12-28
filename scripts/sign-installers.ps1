# scripts/sign-installers.ps1 - Authenticode-sign every file in `-Path`,
# or say why it cannot.
#
# Microsoft's installer scan treats an unsigned installer that installs a Windows
# service and chains another driver installer as a file nobody stands behind:
# the v0.3.1 submission passed every manifest check and was then blocked by
# that scan. Signing with a trusted certificate is what makes the publisher
# known.
#
# The certificate is a `.pfx`, base64 in SIGNING_CERTIFICATE_BASE64 with its
# password in SIGNING_CERTIFICATE_PASSWORD. Neither is in this repository. When
# they are absent this script prints one notice and exits 0: a release is not
# failed for a signing identity nobody configured yet, and an unsigned build is
# still a build. `signtool` is part of the Windows SDK on the runner; the WiX
# Burn bundle is signed as one file, after the MSI that it carries.
#
# The decoded PFX lives in a freshly created directory under RUNNER_TEMP whose
# ACL allows only the current user, and the password is imported with
# Import-PfxCertificate rather than passed to signtool in argv. Both the
# certificate and the directory are removed in a finally block, so a failed
# signing run leaves no private key on disk.
param(
    [Parameter(Mandatory = $true)]
    [string]$Path
)

$ErrorActionPreference = 'Stop'

if (-not $env:SIGNING_CERTIFICATE_BASE64) {
    Write-Host "::notice::SIGNING_CERTIFICATE_BASE64 is not set, so '$Path' is not Authenticode-signed. Add the code-signing certificate secrets to sign every release."
    exit 0
}
if (-not $env:RUNNER_TEMP) {
    throw 'RUNNER_TEMP is not set, so there is nowhere private to unpack the signing certificate.'
}

$tempDir = Join-Path $env:RUNNER_TEMP ("codesign-" + (New-Guid).ToString('N'))
New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

# Restrict the directory to the current user before writing the certificate.
$acl = Get-Acl -Path $tempDir
$acl.SetAccessRuleProtection($true, $false)
$me = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
    $me,
    [System.Security.AccessControl.FileSystemRights]::FullControl,
    ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
    [System.Security.AccessControl.PropagationFlags]::None,
    [System.Security.AccessControl.AccessControlType]::Allow)
$acl.SetAccessRule($rule)
Set-Acl -Path $tempDir -AclObject $acl

$pfx = Join-Path $tempDir 'codesign.pfx'
$thumbprint = $null
$signed = 0
try {
    [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:SIGNING_CERTIFICATE_BASE64))
    $secure = ConvertTo-SecureString -String $env:SIGNING_CERTIFICATE_PASSWORD -AsPlainText -Force
    $cert = Import-PfxCertificate -FilePath $pfx -CertStoreLocation 'Cert:\CurrentUser\My' -Password $secure
    if (-not $cert -or -not $cert.Thumbprint) {
        throw "Import-PfxCertificate returned no certificate for $pfx"
    }
    $thumbprint = $cert.Thumbprint

    $signtool = Get-ChildItem `
        (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin\*\x64\signtool.exe') `
        -ErrorAction Stop |
        Sort-Object FullName -Descending |
        Select-Object -First 1
    if (-not $signtool -or -not (Test-Path -LiteralPath $signtool.FullName)) {
        throw 'signtool.exe was not found in the Windows SDK.'
    }
    Write-Host "signing with $($signtool.FullName)"

    foreach ($file in Get-ChildItem $Path) {
        if ($file.PSIsContainer) {
            continue
        }
        & $signtool.FullName sign /fd sha256 /td sha256 /tr 'http://timestamp.digicert.com' `
            /sha1 $thumbprint $file.FullName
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
} finally {
    if ($thumbprint) {
        Remove-Item -Path "Cert:\CurrentUser\My\$thumbprint" -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $tempDir) {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Write-Host "signed $signed file(s) under $Path"
