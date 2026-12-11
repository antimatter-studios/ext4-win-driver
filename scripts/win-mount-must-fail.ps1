# scripts/win-mount-must-fail.ps1 -- consumer-side vm op: the mount command
# MUST refuse. Passes only when the mount process exits non-zero on its own,
# its output matches -ExpectOutput, it never printed the ready line, and no
# drive letter appeared.
#
# The harness's own ops (scripts/vm/win-*.ps1) are all "mount, then act":
# they treat a mount that exits early as a failure and look only at the exit
# code. A refusal test needs the opposite, and needs to read what the driver
# said, so it lives here, in the consumer. ASCII only, no here-strings, so
# Windows PowerShell 5.1 parses it whatever the line endings.

param(
    [Parameter(Mandatory=$true)] [string]$BinaryCmd,
    [Parameter(Mandatory=$true)] [string]$ReadyLine,
    [Parameter(Mandatory=$true)] [string]$Drive,
    [Parameter(Mandatory=$true)] [string]$ExpectOutput,
    [int]$ExitTimeoutSeconds = 30
)

$ErrorActionPreference = 'Stop'

# Same __none__ convention as the harness: an unset optional field collapses
# to the sentinel, which must not reach the mount command line.
$BinaryCmd = (($BinaryCmd -split '\s+') | Where-Object { $_ -ne '__none__' }) -join ' '

if (Test-Path -LiteralPath "${Drive}:\") {
    [Console]::Error.WriteLine("precondition: ${Drive}: already exists before the mount; refusing to judge the result")
    exit 1
}

$diag = Join-Path $env:TEMP 'ext4-mount-must-fail'
New-Item -ItemType Directory -Path $diag -Force | Out-Null
$stdout = Join-Path $diag 'stdout.txt'
$stderr = Join-Path $diag 'stderr.txt'
Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $stdout, $stderr

$proc = Start-Process -FilePath 'cmd.exe' `
    -ArgumentList @('/c', $BinaryCmd) `
    -NoNewWindow -PassThru `
    -RedirectStandardOutput $stdout `
    -RedirectStandardError  $stderr

$exited = $proc.WaitForExit($ExitTimeoutSeconds * 1000)
if (-not $exited) {
    & taskkill.exe /T /F /PID $proc.Id 2>&1 | Out-Null
    [Console]::Error.WriteLine("mount was still running after ${ExitTimeoutSeconds}s: it must refuse and exit, not stay mounted")
    exit 1
}
$proc.WaitForExit()
$code = $proc.ExitCode

$out = Get-Content -Raw -LiteralPath $stdout -ErrorAction SilentlyContinue
$err = Get-Content -Raw -LiteralPath $stderr -ErrorAction SilentlyContinue
if ($null -eq $out) { $out = '' }
if ($null -eq $err) { $err = '' }

$fails = @()
if ($code -eq 0) { $fails += "mount exited 0; it must exit non-zero" }
if ($out -match $ReadyLine) { $fails += "mount printed its ready line '$ReadyLine'; it mounted" }
if (Test-Path -LiteralPath "${Drive}:\") { $fails += "${Drive}: exists after the mount command ended" }
if (-not (($err + "`n" + $out) -match $ExpectOutput)) {
    $fails += "output does not match '$ExpectOutput'"
}

if ($fails.Count -gt 0) {
    [Console]::Error.WriteLine("win-mount-must-fail: " + ($fails -join ' / '))
    [Console]::Error.WriteLine("exit code: $code")
    [Console]::Error.WriteLine("stderr: $err")
    [Console]::Error.WriteLine("stdout: $out")
    exit 1
}
Write-Output "ok: mount refused (exit $code), output matched '$ExpectOutput'"
exit 0
