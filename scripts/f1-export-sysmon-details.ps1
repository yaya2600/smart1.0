#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$OutFile = 'D:\HK\smart1.0\docs\refactor\f1-elevated-events-detail.json'
)
$ErrorActionPreference = 'Stop'
try {
    $events = @(Get-WinEvent -LogName 'Microsoft-Windows-Sysmon/Operational' -ErrorAction Stop)
    $rows = foreach ($event in $events) {
        [pscustomobject]@{
            time = $event.TimeCreated.ToString('o')
            id = [int]$event.Id
            message = [string]$event.Message
        }
    }
    $json = $rows | ConvertTo-Json -Depth 4
    [IO.File]::WriteAllText($OutFile, $json + "`n", (New-Object Text.UTF8Encoding($false)))
    Write-Host ("exported {0} Sysmon events to {1}" -f $events.Count, $OutFile)
} catch {
    Write-Host ("failed: " + $_.Exception.Message)
    exit 1
}
