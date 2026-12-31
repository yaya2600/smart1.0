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
    'BOF_CRASH_VEH', 'BOF: ',
    'Chrome/136', '127.0.0.1:40056'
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

# 5) PE import table: our own code must not statically import sensitive APIs.
#    Rust std / the allocator still contribute a few runtime-reserved names
#    (CreateProcessW for std::process, PRNG/dynamic-loader helpers, Heap*);
#    those are listed explicitly so any *new* sensitive import is a failure.
function Convert-RvaToOffset {
    param([uint32]$Rva)
    for ($index = 0; $index -lt $script:sectionCount; $index++) {
        $va = $script:sectionVas[$index]
        $size = $script:sectionSizes[$index]
        if ($Rva -ge $va -and $Rva -lt ($va + $size)) {
            return [int]($script:sectionRawPtrs[$index] + ($Rva - $va))
        }
    }
    return -1
}

function Read-AsciiZ {
    param([int]$Offset)
    $builder = New-Object System.Text.StringBuilder
    $cursor = $Offset
    while ($cursor -lt $bytes.Length) {
        $value = $bytes[$cursor]
        if ($value -eq 0) { break }
        [void]$builder.Append([char]$value)
        $cursor++
    }
    return $builder.ToString()
}

$peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
$importNames = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::Ordinal)
try {
    if ([BitConverter]::ToUInt32($bytes, $peOffset) -ne 0x00004550) {
        throw 'missing PE signature'
    }
    $coff = $peOffset + 4
    $sectionCount = [int][BitConverter]::ToUInt16($bytes, $coff + 2)
    $optionalSize = [int][BitConverter]::ToUInt16($bytes, $coff + 16)
    $optional = $coff + 20
    if ([BitConverter]::ToUInt16($bytes, $optional) -ne 0x20B) {
        throw 'expected PE32+ (x64) image'
    }
    $importRva = [BitConverter]::ToUInt32($bytes, $optional + 0x78)
    $importSize = [BitConverter]::ToUInt32($bytes, $optional + 0x7C)
    if ($importRva -eq 0 -or $importSize -eq 0) { throw 'missing import directory' }
    $sectionTable = $optional + $optionalSize
    $script:sectionCount = $sectionCount
    $script:sectionVas = @()
    $script:sectionSizes = @()
    $script:sectionRawPtrs = @()
    for ($index = 0; $index -lt $sectionCount; $index++) {
        $entry = $sectionTable + ($index * 40)
        $virtualSize = [BitConverter]::ToUInt32($bytes, $entry + 8)
        $virtualAddress = [BitConverter]::ToUInt32($bytes, $entry + 12)
        $rawSize = [BitConverter]::ToUInt32($bytes, $entry + 16)
        $rawPointer = [BitConverter]::ToUInt32($bytes, $entry + 20)
        $script:sectionVas += $virtualAddress
        $script:sectionRawPtrs += $rawPointer
        $script:sectionSizes += [Math]::Max($virtualSize, $rawSize)
    }
    $descriptor = Convert-RvaToOffset $importRva
    if ($descriptor -lt 0) { throw 'bad import directory RVA' }
    while ($true) {
        $originalFirstThunk = [BitConverter]::ToUInt32($bytes, $descriptor)
        $nameRva = [BitConverter]::ToUInt32($bytes, $descriptor + 12)
        $firstThunk = [BitConverter]::ToUInt32($bytes, $descriptor + 16)
        if ($originalFirstThunk -eq 0 -and $nameRva -eq 0 -and $firstThunk -eq 0) { break }
        $thunkRva = $originalFirstThunk
        if ($thunkRva -eq 0) { $thunkRva = $firstThunk }
        $thunkOffset = Convert-RvaToOffset $thunkRva
        if ($thunkOffset -lt 0) { throw 'bad import thunk RVA' }
        while ($true) {
            $thunk = [BitConverter]::ToUInt64($bytes, $thunkOffset)
            if ($thunk -eq 0) { break }
            if (($thunk -shr 63) -eq 0) {
                $hintNameRva = [uint32]($thunk -band 0x7FFFFFFF)
                $hintNameOffset = Convert-RvaToOffset $hintNameRva
                if ($hintNameOffset -lt 0) { throw 'bad hint/name RVA' }
                [void]$importNames.Add((Read-AsciiZ ($hintNameOffset + 2)))
            }
            $thunkOffset += 8
        }
        $descriptor += 20
    }
    Write-Host ("PE import table parsed: {0} named imports" -f $importNames.Count)
    $forbidden = @(
        'OpenProcess', 'CreateRemoteThread', 'WriteProcessMemory', 'VirtualAllocEx',
        'VirtualProtectEx', 'LoadLibraryA', 'LoadLibraryW', 'VirtualAlloc', 'VirtualFree',
        'Process32FirstW', 'Process32NextW', 'GlobalAlloc', 'GlobalLock', 'GlobalUnlock'
    )
    foreach ($api in $forbidden) {
        if ($importNames.Contains($api)) {
            Write-Host ("FAIL  sensitive API statically imported: {0}" -f $api)
            $failures++
        } else {
            Write-Host ("ok    sensitive import absent         : {0}" -f $api)
        }
    }
    $runtimeReserved = @(
        'CreateProcessW', 'CreateToolhelp32Snapshot', 'GetModuleHandleA', 'GetModuleHandleW',
        'GetProcAddress', 'VirtualProtect', 'HeapAlloc', 'HeapFree'
    )
    foreach ($api in $runtimeReserved) {
        if ($importNames.Contains($api)) {
            Write-Host ("note  runtime-reserved import present : {0} (runtime/library whitelist)" -f $api)
        }
    }
} catch {
    Write-Host ("FAIL  PE import table parse failed: {0}" -f $_.Exception.Message)
    $failures++
}

if ($failures -gt 0) {
    Write-Host ("RESULT: FAIL ({0} finding(s))" -f $failures)
    exit 1
}
Write-Host 'RESULT: PASS (0 findings)'
exit 0
