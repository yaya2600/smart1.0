#requires -Version 5.1
<#
WS-F1 提权采集：装/复用 Sysmon，运行指定的 Specter 测试，输出前后日志差异。

必须用管理员 PowerShell 运行。只做只读采集与 Sysmon 安装，不修改 Defender 配置。
#>
[CmdletBinding()]
param(
    [string]$Repo = 'D:\HK\smart1.0',
    [string]$ArtifactDir = 'D:\HK\smart1.0\docs\refactor\f1-artifacts-2027-01-02',
    [string]$OutFile = 'D:\HK\smart1.0\docs\refactor\f1-elevated-2027-01-02.json',
    [string]$LogFile = 'D:\HK\smart1.0\docs\refactor\f1-elevated-2027-01-02.log'
)

$ErrorActionPreference = 'Stop'
$script:Failure = $null
$script:Result = $null
function Step([string]$message) {
    Write-Host ("[{0}] {1}" -f (Get-Date -Format o), $message)
}

function Get-DefenderSummary {
    $log = 'Microsoft-Windows-Windows Defender/Operational'
    try {
        $events = @(Get-WinEvent -LogName $log -ErrorAction Stop)
        return [ordered]@{
            available = $true
            count = $events.Count
            newest = if ($events.Count -gt 0) { $events[0].TimeCreated.ToString('o') } else { $null }
            oldest = if ($events.Count -gt 0) { $events[-1].TimeCreated.ToString('o') } else { $null }
        }
    } catch {
        return [ordered]@{ available = $false; error = $_.Exception.Message }
    }
}

function Get-DefenderNewEvents([datetime]$start) {
    $alertIds = @(1116, 1117, 1118, 1119, 1121)
    try {
        $events = @(Get-WinEvent -FilterHashtable @{
            LogName = 'Microsoft-Windows-Windows Defender/Operational'; StartTime = $start
        } -ErrorAction Stop)
        $byId = @($events | Group-Object Id | Sort-Object Count -Descending | ForEach-Object {
            [ordered]@{ id = [int]$_.Name; count = $_.Count; level = $_.Group[0].LevelDisplayName }
        })
        $alerts = @($events | Where-Object { $_.Id -in $alertIds } | ForEach-Object {
            [ordered]@{
                time = $_.TimeCreated.ToString('o')
                id = [int]$_.Id
                level = $_.LevelDisplayName
                first_line = (($_.Message -split "`n")[0]).Trim()
            }
        })
        return [ordered]@{ total = $events.Count; by_id = $byId; alerts = $alerts }
    } catch {
        return [ordered]@{ total = 0; by_id = @(); alerts = @(); error = $_.Exception.Message }
    }
}

function Get-SysmonSummary([datetime]$start) {
    try {
        $events = @(Get-WinEvent -FilterHashtable @{
            LogName = 'Microsoft-Windows-Sysmon/Operational'; StartTime = $start
        } -ErrorAction Stop)
        $byId = @($events | Group-Object Id | Sort-Object Count -Descending | ForEach-Object {
            [ordered]@{ id = [int]$_.Name; count = $_.Count }
        })
        $relevant = @(1, 2, 3, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15, 22, 25, 26)
        $samples = @($events | Where-Object { $_.Id -in $relevant } |
            Group-Object Id | ForEach-Object {
                $group = $_.Group | Select-Object -First 2
                foreach ($event in $group) {
                    $lines = @($event.Message -split "`r?`n" | Select-Object -First 3)
                    [ordered]@{
                        time = $event.TimeCreated.ToString('o')
                        id = [int]$event.Id
                        sample = (($lines -join ' | ').Trim())
                    }
                }
            })
        return [ordered]@{ available = $true; total = $events.Count; by_id = $byId; samples = $samples }
    } catch {
        return [ordered]@{ available = $false; total = 0; by_id = @(); samples = @(); error = $_.Exception.Message }
    }
}

try {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw '需要管理员权限：请在桌面弹出的 UAC 中点击“是”，或在管理员 PowerShell 中运行本脚本'
    }

    New-Item -ItemType Directory -Force -Path $ArtifactDir | Out-Null
    $transcript = Join-Path $ArtifactDir 'f1-elevated-transcript.txt'
    Start-Transcript -Path $transcript -Force | Out-Null

    # ── Sysmon 安装或复用 ─────────────────────────────────────────────
    $sysmonDir = 'C:\Users\yaya2\tools\sysmon'
    New-Item -ItemType Directory -Force -Path $sysmonDir | Out-Null
    $sysmonExe = Join-Path $sysmonDir 'Sysmon64.exe'
    if (-not (Test-Path -LiteralPath $sysmonExe)) {
        Step '下载 Sysmon（Microsoft Sysinternals）'
        $zip = Join-Path $sysmonDir 'Sysmon.zip'
        Invoke-WebRequest -Uri 'https://download.sysinternals.com/files/Sysmon.zip' -OutFile $zip -UseBasicParsing
        Expand-Archive -LiteralPath $zip -DestinationPath $sysmonDir -Force
    }
    if (-not (Test-Path -LiteralPath $sysmonExe)) { throw '解压后找不到 Sysmon64.exe' }
    $sig = Get-AuthenticodeSignature -LiteralPath $sysmonExe
    if (([string]$sig.Status -ne 'Valid') -or ($sig.SignerCertificate.Subject -notmatch 'Microsoft')) {
        throw "Sysmon 签名校验失败: status=$($sig.Status) subject=$($sig.SignerCertificate.Subject)"
    }
    $sysmonVersion = (Get-Item -LiteralPath $sysmonExe).VersionInfo.FileVersion
    $service = Get-Service -Name 'Sysmon64' -ErrorAction SilentlyContinue
    $sysmonFreshInstall = $false
    if (-not $service) {
        Step '安装 Sysmon 服务（默认事件）'
        & $sysmonExe -accepteula -i 2>&1 | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Sysmon 安装失败，退出码 $LASTEXITCODE" }
        $sysmonFreshInstall = $true
        $service = Get-Service -Name 'Sysmon64' -ErrorAction Stop
    } else {
        Step 'Sysmon64 已安装，沿用现有配置'
        if ($service.Status -ne 'Running') { Start-Service -Name 'Sysmon64' }
    }

    # 新装时尝试启用我们自己的全量采集配置；失败则保留默认配置并如实记录。
    $configPath = Join-Path $sysmonDir 'f1-sysmon-config.xml'
    $configApplied = $false
    if ($sysmonFreshInstall) {
        $configXml = @'
<Sysmon schemaversion="4.50">
  <EventFiltering>
    <RuleGroup name="f1-all" groupRelation="or">
      <ProcessCreate onmatch="exclude" />
      <FileCreateTime onmatch="exclude" />
      <NetworkConnect onmatch="exclude" />
      <ProcessTerminate onmatch="exclude" />
      <DriverLoad onmatch="exclude" />
      <ImageLoad onmatch="exclude" />
      <CreateRemoteThread onmatch="exclude" />
      <RawAccessRead onmatch="exclude" />
      <ProcessAccess onmatch="exclude" />
      <FileCreate onmatch="exclude" />
      <RegistryEvent onmatch="exclude" />
      <DnsQuery onmatch="exclude" />
    </RuleGroup>
  </EventFiltering>
</Sysmon>
'@
        [IO.File]::WriteAllText($configPath, $configXml, (New-Object Text.UTF8Encoding($false)))
        Step '尝试应用 F1 Sysmon 全量采集配置'
        & $sysmonExe -accepteula -c $configPath 2>&1 | Out-Host
        if ($LASTEXITCODE -eq 0) {
            $configApplied = $true
        } else {
            Step '自定义 Sysmon 配置未被接受，保留默认配置'
        }
    }

    $defenderStatus = $null
    try {
        $status = Get-MpComputerStatus -ErrorAction Stop
        $defenderStatus = [ordered]@{
            available = $true
            antivirus_enabled = $status.AntivirusEnabled
            realtime_protection = $status.RealTimeProtectionEnabled
            behavior_monitor = $status.BehaviorMonitorEnabled
            signature_version = $status.AntivirusSignatureVersion
            signature_updated = $status.AntivirusSignatureLastUpdated.ToString('o')
        }
    } catch {
        $defenderStatus = [ordered]@{ available = $false; error = $_.Exception.Message }
    }

    $products = @()
    try {
        $products = @(Get-CimInstance -Namespace 'root/SecurityCenter2' -ClassName AntiVirusProduct -ErrorAction Stop |
            ForEach-Object {
                [ordered]@{ display_name = $_.displayName; product_state = $_.productState }
            })
    } catch {
        $products = @()
    }

    $defenderBefore = Get-DefenderSummary
    Step '运行 specter 全量测试（约 2 分钟）'
    $env:Path = 'C:\Users\yaya2\tools\nasm\nasm-2.16.03;C:\Users\yaya2\tools\w64devkit\w64devkit\bin;C:\Users\yaya2\.cargo\bin;' + $env:Path
    $testLog = Join-Path $ArtifactDir 'f1-specter-tests.txt'
    $testStart = Get-Date
    Push-Location -LiteralPath $Repo
    try {
        & cargo +stable-x86_64-pc-windows-gnu test -p specter --lib -- --test-threads=1 *> $testLog
        $testExit = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    $testEnd = Get-Date
    Step "测试完成，退出码 $testExit"

    $sysmonAfter = Get-SysmonSummary $testStart
    $defenderAfter = Get-DefenderSummary
    $defenderNew = Get-DefenderNewEvents $testStart

    $script:Result = [ordered]@{
        schema = 'specter-f1-elevated-observation/1'
        started_at = $testStart.ToString('o')
        ended_at = $testEnd.ToString('o')
        is_admin = $true
        host = [ordered]@{
            computer = $env:COMPUTERNAME
            user = $env:USERNAME
            os = [Environment]::OSVersion.VersionString
        }
        sysmon = [ordered]@{
            installed = $true
            fresh_install = $sysmonFreshInstall
            version = $sysmonVersion
            custom_config_applied = $configApplied
            service_status = (Get-Service -Name 'Sysmon64').Status.ToString()
        }
        defender_status = $defenderStatus
        security_products = $products
        test = [ordered]@{
            command = 'cargo +stable-x86_64-pc-windows-gnu test -p specter --lib -- --test-threads=1'
            exit_code = $testExit
            log_file = $testLog
            tail = @(Get-Content -LiteralPath $testLog -Tail 12 -Encoding UTF8)
        }
        defender_before = $defenderBefore
        defender_after = $defenderAfter
        defender_new_events = $defenderNew
        sysmon_events_since_test_start = $sysmonAfter
        notes = @(
            '这是 Windows Defender + Sysmon 的本机基线，不等于商业 EDR 告警矩阵。',
            'ETW-TI / 商业 EDR 仍需在隔离测试机上用目标产品采集。',
            'Defender 日志无 1116/1117 告警不等于行为不可见；需结合 Sysmon 事件与真实 EDR 判读。'
        )
    }
    Step '采集完成'
} catch {
    $script:Failure = $_.Exception.Message
    Step "失败: $($_.Exception.Message)"
} finally {
    try {
        $payload = if ($script:Result) { $script:Result } else {
            [ordered]@{
                schema = 'specter-f1-elevated-observation/1'
                failed = $true
                error = $script:Failure
                time = (Get-Date).ToString('o')
            }
        }
        $json = $payload | ConvertTo-Json -Depth 10
        [IO.File]::WriteAllText($OutFile, $json + "`n", (New-Object Text.UTF8Encoding($false)))
    } catch {
        Write-Warning "写结果 JSON 失败: $($_.Exception.Message)"
    }
    try { Stop-Transcript | Out-Null } catch { }
}
if ($script:Failure) { exit 1 }
