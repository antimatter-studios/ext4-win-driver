<#
.SYNOPSIS
  Mount an ext4 image as a Windows drive letter via WinFsp.

.DESCRIPTION
  Thin PowerShell wrapper around `ext4.exe mount`. Accepts an optional
  image path; if omitted, opens an Open-File dialog so the user can pick
  one. Picks the first free drive letter (Z:..D:) and runs the mount in
  the foreground -- Ctrl-C unmounts.

  Installed alongside ext4.exe in `%ProgramFiles%\ext4-win-driver\`.

.PARAMETER ImagePath
  Path to an ext4 image (.img) or whole-disk image. Optional.

.PARAMETER DriveLetter
  Force a specific drive letter (e.g. 'X:'). Optional. Default: first free.

.PARAMETER Part
  1-indexed partition number for whole-disk images. Optional.

.PARAMETER ReadOnly
  Mount read-only. Default is read-write -- pass this switch when you
  want to be sure nothing on the disk gets touched (forensics, damaged
  filesystem inspection, etc).

.EXAMPLE
  Mount-Ext4.ps1 C:\images\rootfs.img
  Mount-Ext4.ps1 -ImagePath disk.img -DriveLetter Y: -Part 1
  Mount-Ext4.ps1 -ImagePath disk.img -ReadOnly  # safe inspection mode
  Mount-Ext4.ps1                                # opens file picker
#>

[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [string]$ImagePath,

    [Parameter()]
    [string]$DriveLetter,

    [Parameter()]
    [int]$Part,

    [Parameter()]
    [switch]$ReadOnly
)

$ErrorActionPreference = 'Stop'

# ----------------------------------------------------------------------------
# Locate ext4.exe. The installed copy lives next to this script in Program
# Files; the known Program Files path is the only fallback before failing.
# Never resolve ext4.exe through PATH, where a directory earlier on the
# search path could supply a different binary.
# ----------------------------------------------------------------------------
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$exeCandidates = @(
    (Join-Path $scriptDir 'ext4.exe'),
    (Join-Path (Join-Path $env:ProgramFiles 'ext4-win-driver') 'ext4.exe')
)
$ext4Exe = $exeCandidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
if (-not $ext4Exe) {
    Write-Error "ext4.exe not found next to this script ($scriptDir) or in Program Files."
    exit 1
}

# ----------------------------------------------------------------------------
# If no image path was supplied, pop the Open-File dialog.
# ----------------------------------------------------------------------------
if (-not $ImagePath) {
    Add-Type -AssemblyName System.Windows.Forms
    $dlg = New-Object System.Windows.Forms.OpenFileDialog
    $dlg.Title = 'Select an ext4 image to mount'
    $dlg.Filter = 'Disk images (*.img;*.iso;*.bin;*.raw)|*.img;*.iso;*.bin;*.raw|All files (*.*)|*.*'
    $dlg.CheckFileExists = $true
    if ($dlg.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) {
        Write-Host 'Cancelled.'
        exit 0
    }
    $ImagePath = $dlg.FileName
}

if (-not (Test-Path $ImagePath)) {
    Write-Error "Image not found: $ImagePath"
    exit 1
}

# ----------------------------------------------------------------------------
# Pick a drive letter if the user didn't supply one. Walk Z..D and grab the
# first letter that isn't currently a PSDrive.
# ----------------------------------------------------------------------------
function Get-FreeDriveLetter {
    $used = @(Get-PSDrive -PSProvider FileSystem | ForEach-Object { $_.Name.ToUpper() })
    foreach ($c in [char[]]'ZYXWVUTSRQPONMLKJIHGFED') {
        if ($used -notcontains "$c") { return "${c}:" }
    }
    throw 'No free drive letter available (D..Z all in use).'
}

if (-not $DriveLetter) {
    $DriveLetter = Get-FreeDriveLetter
}

# Normalise: 'X' -> 'X:'.
if ($DriveLetter -notmatch ':$') { $DriveLetter += ':' }

# ----------------------------------------------------------------------------
# Run the mount in the foreground. Ctrl-C in the console unmounts.
# ----------------------------------------------------------------------------
$args = @('mount', $ImagePath, '--drive', $DriveLetter)
if ($PSBoundParameters.ContainsKey('Part')) {
    $args += @('--part', "$Part")
}
if ($ReadOnly) {
    $args += '--ro'
}

$mode = if ($ReadOnly) { 'read-only' } else { 'read-write' }
Write-Host "Mounting $ImagePath at $DriveLetter ($mode) ..."
Write-Host "Ctrl-C in this window to unmount."
Write-Host ""

& $ext4Exe @args
exit $LASTEXITCODE
