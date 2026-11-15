#requires -Version 5.1
<#
.SYNOPSIS
    常驻启动 vite dev server（master UI 前端热更新服务）。
.SYNTAX
    scripts\start-vite.ps1
.NOTES
    Tauri debug 构建只认 tauri.conf.json 的 devUrl（http://localhost:1420），
    不加载 frontendDist，所以必须先起本服务再启动 SmartLink.exe。
    日志写到 master\logs\vite-YYYYMMDD.log。
#>

# 脚本所在目录的上一级即 master 项目根（本脚本固定在 master\scripts\ 下）
$ErrorActionPreference = "Stop"
$ScriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$MasterRoot = Split-Path -Parent $ScriptRoot
$VitePort  = 1420
$LogDir    = Join-Path $MasterRoot "logs"
$LogFile   = Join-Path $LogDir ("vite-{0}.log" -f (Get-Date -Format "yyyyMMdd"))

if (-not (Test-Path -LiteralPath $LogDir)) {
    New-Item -ItemType Directory -Path $LogDir -Force | Out-Null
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
if (Test-PortReady -Port $VitePort) {
    Write-Host ("[vite] port {0} already serving, nothing to do" -f $VitePort)
    exit 0
}

# node 不在 PATH 时回退到 Codex 运行时自带的 node
$nodeExe = (Get-Command node -ErrorAction SilentlyContinue).Source
if (-not $nodeExe) {
    $nodeExe = "C:\Users\Administrator\.cache\codex-runtimes\codex-primary-runtime\dependencies\node\bin\node.exe"
    if (-not (Test-Path -LiteralPath $nodeExe)) {
        Write-Host "[vite] FATAL: node.exe not found on PATH nor in Codex runtime"
        exit 1
    }
}

$viteBin = Join-Path $MasterRoot "node_modules\vite\bin\vite.js"
if (-not (Test-Path -LiteralPath $viteBin)) {
    Write-Host ("[vite] FATAL: vite entry not found: {0}" -f $viteBin)
    exit 1
}

Set-Location -LiteralPath $MasterRoot
Write-Host ("[vite] starting on port {0}, node={1}" -f $VitePort, $nodeExe)
# *> 同时重定向输出流与错误流到日志；前台运行，由计划任务托管
& $nodeExe $viteBin --port $VitePort --strictPort *> $LogFile
