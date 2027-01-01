#requires -Version 5.1
<#
.SYNOPSIS
  Reproducible local OPSEC baseline for the Specter release binary (WS-F1).

.DESCRIPTION
  Produces a JSON baseline capturing PE import-table exposure, selected
  plaintext fingerprints, binary size/hash, and expected runtime OPSEC
  settings (indirect syscalls, KnownDlls SSN source, hardened sleep, master-
  supplied persistence names and plugin assets). This is a static/inventory
  baseline, not an EDR alert matrix: real EDR/Sysmon/ETW-TI alerts still
  require an external lab run, which is recorded separately in
  docs/refactor/EDR-TELEMETRY-MATRIX.md.

.PARAMETER Exe
  Path to specter.exe (default: target\release\specter.exe).

.PARAMETER OutFile
  Optional JSON output path. Prints to stdout when omitted.
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\specter.exe'),
    [string]$OutFile = ''
)

$ErrorActionPreference = 'Stop'
$exePath = (Resolve-Path -LiteralPath $Exe).Path
$bytes = [System.IO.File]::ReadAllBytes($exePath)
$ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
$utf16 = [System.Text.Encoding]::Unicode.GetString($bytes)
$sha256 = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash.ToLowerInvariant()

function Convert-RvaToOffset {
    param([uint32]$Rva)
    for ($i = 0; $i -lt $script:sectionCount; $i++) {
        $start = $script:sectionVas[$i]
        $end = $start + [Math]::Max($script:sectionVirtualSizes[$i], $script:sectionRawSizes[$i])
        if ($Rva -ge $start -and $Rva -lt $end) {
            return [int]($script:sectionRawPtrs[$i] + ($Rva - $start))
        }
    }
    return -1
}

function Read-AsciiZ {
    param([int]$Offset)
    $sb = New-Object System.Text.StringBuilder
    $cursor = $Offset
    while ($cursor -lt $bytes.Length) {
        $ch = $bytes[$cursor]
        if ($ch -eq 0) { break }
        [void]$sb.Append([char]$ch)
        $cursor++
    }
    return $sb.ToString()
}

$imports = @()
$pe = [BitConverter]::ToInt32($bytes, 0x3C)
if ([BitConverter]::ToUInt32($bytes, $pe) -eq 0x00004550) {
    $coff = $pe + 4
    $script:sectionCount = [int][BitConverter]::ToUInt16($bytes, $coff + 2)
    $optSize = [int][BitConverter]::ToUInt16($bytes, $coff + 16)
    $opt = $coff + 20
    if ([BitConverter]::ToUInt16($bytes, $opt) -eq 0x20B) {
        $importRva = [BitConverter]::ToUInt32($bytes, $opt + 0x78)
        $sectionTable = $opt + $optSize
        $script:sectionVas = @()
        $script:sectionVirtualSizes = @()
        $script:sectionRawSizes = @()
        $script:sectionRawPtrs = @()
        for ($i = 0; $i -lt $script:sectionCount; $i++) {
            $entry = $sectionTable + ($i * 40)
            $script:sectionVirtualSizes += [BitConverter]::ToUInt32($bytes, $entry + 8)
            $script:sectionVas += [BitConverter]::ToUInt32($bytes, $entry + 12)
            $script:sectionRawSizes += [BitConverter]::ToUInt32($bytes, $entry + 16)
            $script:sectionRawPtrs += [BitConverter]::ToUInt32($bytes, $entry + 20)
        }
        $desc = Convert-RvaToOffset $importRva
        if ($desc -ge 0) {
            while ($true) {
                $oft = [BitConverter]::ToUInt32($bytes, $desc)
                $nameRva = [BitConverter]::ToUInt32($bytes, $desc + 12)
                $ft = [BitConverter]::ToUInt32($bytes, $desc + 16)
                if ($oft -eq 0 -and $nameRva -eq 0 -and $ft -eq 0) { break }
                $dllOff = Convert-RvaToOffset $nameRva
                $dllName = if ($dllOff -ge 0) { Read-AsciiZ $dllOff } else { '<unknown>' }
                $thunkRva = if ($oft -ne 0) { $oft } else { $ft }
                $thunkOff = Convert-RvaToOffset $thunkRva
                if ($thunkOff -ge 0) {
                    while ($true) {
                        $thunk = [BitConverter]::ToUInt64($bytes, $thunkOff)
                        if ($thunk -eq 0) { break }
                        if (($thunk -shr 63) -eq 0) {
                            $hintOff = Convert-RvaToOffset ([uint32]($thunk -band 0x7FFFFFFF))
                            if ($hintOff -ge 0) {
                                $imports += [pscustomobject]@{
                                    dll = $dllName
                                    api = (Read-AsciiZ ($hintOff + 2))
                                }
                            }
                        }
                        $thunkOff += 8
                    }
                }
                $desc += 20
            }
        }
    }
}

$forbiddenApis = @(
    'OpenProcess', 'CreateRemoteThread', 'WriteProcessMemory', 'VirtualAllocEx',
    'VirtualProtectEx', 'LoadLibraryA', 'LoadLibraryW', 'VirtualAlloc', 'VirtualFree',
    'Process32FirstW', 'Process32NextW', 'GlobalAlloc', 'GlobalLock', 'GlobalUnlock'
)
$runtimeApis = @(
    'CreateProcessW', 'CreateToolhelp32Snapshot', 'GetModuleHandleA', 'GetModuleHandleW',
    'GetProcAddress', 'VirtualProtect', 'HeapAlloc', 'HeapFree'
)
$apiNames = @($imports | ForEach-Object { $_.api })
$forbiddenHits = @($forbiddenApis | Where-Object { $apiNames -contains $_ })
$runtimeHits = @($runtimeApis | Where-Object { $apiNames -contains $_ })

$stringMarkers = @(
    'WinSync', 'WinSyncSystem', 'Windows Sync Service', 'com_stub.ini', 'specter_com_stub',
    'Chrome/136', '127.0.0.1:40056', 'BeaconDataParse', 'SlEmitChunk',
    'token.dll', 'net.dll', 'kerberos.dll'
)
$markerHits = @{}
foreach ($marker in $stringMarkers) {
    $markerHits[$marker] = [int](([regex]::Matches($ascii, [regex]::Escape($marker))).Count +
        ([regex]::Matches($utf16, [regex]::Escape($marker))).Count)
}

$baseline = [ordered]@{
    schema = 'specter-opsec-baseline/1'
    generated_utc = (Get-Date).ToUniversalTime().ToString('o')
    binary = [ordered]@{
        path = $exePath
        bytes = $bytes.Length
        sha256 = $sha256
    }
    static = [ordered]@{
        named_import_count = $imports.Count
        forbidden_api_hits = $forbiddenHits
        runtime_reserved_api_hits = $runtimeHits
        string_marker_hits = $markerHits
    }
    expected_runtime = [ordered]@{
        indirect_syscalls = $true
        ssn_source = 'KnownDlls clean ntdll, live ntdll fallback'
        indirect_syscall_gadget_source = 'live ntdll (NtAddBootEntry scan)'
        sleep_technique = 'SLEEP_TECHNIQUE_HARDENED (timer queue + heap/rdata XOR + PE header NOACCESS)'
        persistence_names = 'master PSP1 TLV spec (agent_id derived)'
        asset_channel = 'CommandAsset (SHA-256 verified, BOF/plugin DLLs from master)'
        plugin_host = 'kerberos.dll, token.dll, net.dll'
        default_user_agent = 'master baked, neutral Mozilla/5.0 fallback'
    }
    scope_note = 'Static inventory + runtime design expectations; EDR/Sysmon/ETW-TI alert matrix must be collected in a lab run (see docs/refactor/EDR-TELEMETRY-MATRIX.md).'
}

$json = $baseline | ConvertTo-Json -Depth 6
if ($OutFile) {
    [System.IO.File]::WriteAllText($OutFile, $json + "`n", (New-Object System.Text.UTF8Encoding($false)))
    Write-Host ("wrote baseline: {0}" -f $OutFile)
} else {
    Write-Output $json
}
if ($forbiddenHits.Count -gt 0) { exit 1 }
exit 0
