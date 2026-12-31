#requires -Version 5.1
<#
.SYNOPSIS
  Static regression gate for the Specter BOF hardening.

.DESCRIPTION
  Scans a built specter.exe for the plaintext fingerprints that used to be
  present before the hardening work, and checks that none of the embedded
  BOF object files still ship verbatim. Also greps the loader source for the
  RWX allocation constant.

  Exit code: 0 = clean, 1 = at least one finding.

.PARAMETER Exe
  Path to specter.exe (default: target\release\specter.exe).

.PARAMETER Repo
  Path to the smart1.0 repository root (default: parent of this script).
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\specter.exe'),
    [string]$Repo = (Join-Path $PSScriptRoot '..')
)

$ErrorActionPreference = 'Stop'
$repoPath = (Resolve-Path -LiteralPath $Repo).Path
$exePath = (Resolve-Path -LiteralPath $Exe).Path
$bytes = [System.IO.File]::ReadAllBytes($exePath)
$latin = [System.Text.Encoding]::GetEncoding(28591).GetString($bytes)
$ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
$utf16 = [System.Text.Encoding]::Unicode.GetString($bytes)
$failures = 0

Write-Host ("scanning: {0} ({1:N0} bytes)" -f $exePath, $bytes.Length)

# 1) Plaintext API / loader fingerprints that existed before the hardening.
#    Note: "BeaconOutput" is intentionally NOT in this list. It is a
#    DemonCommand enum variant name (command 94) whose Debug metadata is
#    still emitted by the protocol crate; it is not a BOF API lookup string.
$markers = @(
    'BeaconDataParse', 'BeaconDataInt', 'BeaconDataShort', 'BeaconDataExtract',
    'BeaconDataLength', 'BeaconPrintf', 'BeaconGetSpawnTo',
    'BeaconSpawnTemporaryProcess', 'BeaconInjectProcess',
    'BeaconInjectTemporaryProcess', 'BeaconCleanupProcess', 'BeaconIsAdmin',
    'BeaconUseToken', 'BeaconRevertToken',
    'SlEmitChunk', 'SlJobStopRequested', 'SlTcpListen', 'SlTcpOpen',
    'SlTransportSend', 'SlTransportRecv',
    'BOF_CRASH_VEH', 'BOF: '
)
foreach ($marker in $markers) {
    $hit = $ascii.Contains($marker) -or $utf16.Contains($marker)
    if ($hit) {
        Write-Host ("FAIL  plaintext marker present: {0}" -f $marker)
        $failures++
    } else {
        Write-Host ("ok    plaintext marker absent : {0}" -f $marker)
    }
}

# 2) Embedded BOF objects must not ship verbatim: compare a 64-byte header
#    fingerprint (COFF header + start of section table) against the binary.
$bofRoot = Join-Path $repoPath 'agent\specter\bofs'
foreach ($name in 'clipboard', 'fs', 'harvest', 'inject', 'input', 'proc', 'screenshot') {
    $objPath = Join-Path $bofRoot ("{0}\{0}.o" -f $name)
    if (-not (Test-Path -LiteralPath $objPath)) {
        Write-Host ("FAIL  missing BOF object: {0}" -f $objPath)
        $failures++
        continue
    }
    $obj = [System.IO.File]::ReadAllBytes($objPath)
    $fpLen = [Math]::Min(64, $obj.Length)
    $fp = [System.Text.Encoding]::GetEncoding(28591).GetString($obj, 0, $fpLen)
    if ($latin.IndexOf($fp) -ge 0) {
        Write-Host ("FAIL  raw BOF object present in exe: {0}.o" -f $name)
        $failures++
    } else {
        Write-Host ("ok    raw BOF object absent       : {0}.o" -f $name)
    }
}

# 3) The loader source must not allocate RWX pages anymore.
$loader = Join-Path $repoPath 'agent\specter\src\coffeeldr.rs'
if (Test-Path -LiteralPath $loader) {
    $hit = Select-String -LiteralPath $loader -Pattern 'PAGE_EXECUTE_READWRITE' -SimpleMatch
    if ($hit) {
        Write-Host 'FAIL  PAGE_EXECUTE_READWRITE still present in coffeeldr.rs'
        $failures++
    } else {
        Write-Host 'ok    PAGE_EXECUTE_READWRITE absent from coffeeldr.rs'
    }
}

# 4) No command handler should reference the removed fallback outcome enum.
$dispatch = Join-Path $repoPath 'agent\specter\src\dispatch'
$legacy = Get-ChildItem -LiteralPath $dispatch -Recurse -File -Filter *.rs |
    Select-String -Pattern 'ChunkedBofOutcome' -SimpleMatch
if ($legacy) {
    Write-Host 'FAIL  ChunkedBofOutcome still referenced in dispatch/'
    $failures++
} else {
    Write-Host 'ok    ChunkedBofOutcome gone from dispatch/'
}

if ($failures -gt 0) {
    Write-Host ("RESULT: FAIL ({0} finding(s))" -f $failures)
    exit 1
}
Write-Host 'RESULT: PASS (0 findings)'
exit 0
