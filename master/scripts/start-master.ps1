#requires -Version 5.1
<#
.SYNOPSIS
    一键启动 master UI：确保 vite dev server 就绪，然后启动 SmartLink.exe。
.SYNTAX
    scripts\start-master.ps1
.NOTES
    两步启动的原因：tauri.conf.json 同时配了 devUrl 与 frontendDist，
    Tauri 的 debug 构建只认 devUrl（http://localhost:1420），
    不加载 frontendDist（master\dist\）。少起 vite 就会出现 ERR_CONNECTION_REFUSED 白屏。

    托管方式（2026-10-21 实测结论）：本机上由计划任务拉起的进程树里，
    Start-Process 派生的子进程会随父脚本一起被清理，因此 vite 必须由
    独立计划任务 SmartLink-Vite-1420 托管，本脚本只负责按序触发与等待。
#>

param(
    [int]$WaitSeconds = 60
)

$ErrorActionPreference = "Continue"
$ScriptRoot  = Split-Path -Parent $MyInvocation.MyCommand.Path
$MasterRoot  = Split-Path -Parent $ScriptRoot
$WorkspaceRoot = Split-Path -Parent $MasterRoot
$VitePort    = 1420
$ViteTask    = "SmartLink-Vite-1420"
$MasterExe   = Join-Path $WorkspaceRoot "target\debug\SmartLink.exe"
$LogDir      = Join-Path $MasterRoot "logs"
$LogFile     = Join-Path $LogDir ("start-master-{0}.log" -f (Get-Date -Format "yyyyMMddHHmmss"))

if (-not (Test-Path -LiteralPath $LogDir)) {
    New-Item -ItemType Directory -Path $LogDir -Force | Out-Null
}
function Log {
    param([string]$Message)
    $line = ("[{0}] {1}" -f (Get-Date -Format "HH:mm:ss.fff"), $Message)
    Add-Content -LiteralPath $LogFile -Value $line
    Write-Host $line
}
function Test-PortReady {
    param([int]$Port)
    try {
        $r = Invoke-WebRequest -Uri ("http://localhost:{0}/" -f $Port) -TimeoutSec 3 -UseBasicParsing -ErrorAction Stop
        return ($r.StatusCode -eq 200)
    } catch {
        # 连得上但返回错误码，同样说明服务在跑
        return ($_.Exception.Response -ne $null)
    }
}

# ---------- 步骤 1：确保 vite 就绪 ----------
if (Test-PortReady -Port $VitePort) {
    Log ("vite already serving on port {0}, skip" -f $VitePort)
} else {
    $vt = Get-ScheduledTask -TaskName $ViteTask -ErrorAction SilentlyContinue
    if (-not $vt) {
        Log ("FATAL: scheduled task {0} not found; re-register it (see docs\master-startup.md)" -f $ViteTask)
        exit 1
    }
    Log ("vite not up, triggering scheduled task {0}" -f $ViteTask)
    Start-ScheduledTask -TaskName $ViteTask
    $deadline = (Get-Date).AddSeconds($WaitSeconds)
    $ready = $false
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 700
        if (Test-PortReady -Port $VitePort) { $ready = $true; break }
    }
    if (-not $ready) {
        Log ("FATAL: vite not ready within {0}s, abort before starting master" -f $WaitSeconds)
        exit 1
    }
    Log ("vite ready on port {0}" -f $VitePort)
}

# ---------- 步骤 2：启动 SmartLink.exe ----------
if (-not (Test-Path -LiteralPath $MasterExe)) {
    Log ("FATAL: SmartLink.exe not found: {0}" -f $MasterExe)
    exit 1
}
$existing = Get-Process -Name "master" -ErrorAction SilentlyContinue
if ($existing) {
    Log ("SmartLink.exe already running (pid {0}), done" -f ($existing.Id -join ","))
    exit 0
}
# SmartLink.exe 也必须由独立计划任务触发：实测本机上由计划任务拉起的脚本
# 再用 Start-Process 派生的孙进程会随父进程树一起被清理（表现为起不来）。
$MasterTask = "SmartLink-Master-WebView"
if (-not (Test-Path -LiteralPath $MasterExe)) {
    Log ("FATAL: SmartLink.exe not found: {0}" -f $MasterExe)
    exit 1
}
$existing = Get-Process -Name "master" -ErrorAction SilentlyContinue
if ($existing) {
    Log ("SmartLink.exe already running (pid {0}), done" -f ($existing.Id -join ","))
    exit 0
}
$mt = Get-ScheduledTask -TaskName $MasterTask -ErrorAction SilentlyContinue
if (-not $mt) {
    Log ("FATAL: scheduled task {0} not found; re-register it (see docs\master-startup.md)" -f $MasterTask)
    exit 1
}
Log ("triggering scheduled task {0}" -f $MasterTask)
Start-ScheduledTask -TaskName $MasterTask
$deadline = (Get-Date).AddSeconds(30)
$up = $false
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 500
    if (Get-Process -Name "master" -ErrorAction SilentlyContinue) { $up = $true; break }
}
if (-not $up) {
    Log "FATAL: SmartLink.exe did not start within 30s"
    exit 1
}
$m = Get-Process -Name "master" -ErrorAction SilentlyContinue
Log ("SmartLink.exe running (pid {0})" -f ($m.Id -join ","))
Log "DONE: master UI is up"
exit 0
