<#
.SYNOPSIS
    Specter 屏幕推流真机验收采样器（只读）。

.DESCRIPTION
    本脚本不启动、不停止任何进程或计划任务，也不发送任何命令。
    使用顺序：先在 master 界面点开“屏幕监控”，再运行本脚本。
    脚本按固定时长采样 specter 日志中的累计统计，用首尾差值算出
    真实平均帧率与各段耗时，避免只看 5 秒窗口的抖动。

    判据（物理显示器、60Hz 环境）：
      - 平均 encode_fps >= 28：采集与编码端达标（目标 30fps）
      - in_flight = 0 且 dropped = 0：编码器未积压、未丢帧
      - 平均 pump_fps >= 29：推流节拍器跑满

    注意：远程桌面（RDP）会话使用虚拟显示器，刷新率通常只有 30Hz 左右，
    encode_fps 天然上不去；要验收性能必须登录物理控制台会话。

.PARAMETER LogPath
    specter 的标准输出日志路径。

.PARAMETER Seconds
    采样时长（秒），默认 40 秒（日志每 5 秒一条统计，够取 8 个点）。

.EXAMPLE
    powershell -File scripts\verify-screen-stream.ps1 -Seconds 60
#>
[CmdletBinding()]
param(
    [string]$LogPath = 'D:\claude\smart1.0\.tmp\specter-real.log',
    [int]$Seconds = 40
)

$ErrorActionPreference = 'Stop'

# 达标门槛：目标帧率 30fps，留 2 帧余量避免偶发抖动误判。
$TARGET_ENCODE_FPS = 28.0
$TARGET_PUMP_FPS = 29.0

function Read-LogLines {
    param([string]$Path)
    # specter 以独占方式持有 stdout 日志，必须显式声明 ReadWrite 共享才能同时读。
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
    $reader = New-Object System.IO.StreamReader($stream, [System.Text.Encoding]::UTF8)
    try {
        $all = $reader.ReadToEnd()
    } finally {
        $reader.Dispose()
        $stream.Dispose()
    }
    # 按换行切分；UTF-8 解码会把中文显示成乱码，但统计字段都是 ASCII，不影响解析。
    # 日志里可能夹带终端颜色转义（ESC[..m），它会把 encode_fps= 拆成两段，
    # 因此先整段剔除，再做按行切分。
    $clean = [regex]::Replace($all, '\x1B\[[0-9;]*[A-Za-z]', '')
    # UTF-8 解码会把老日志里的中文显示成乱码，但统计字段都是 ASCII，不影响解析。
    return @($clean -split "`r?`n")
}

function Get-StatField {
    param([string]$Line, [string]$Name)
    # 统计行字段格式固定为 key=value，value 为整数或小数。
    $m = [regex]::Match($Line, [regex]::Escape($Name) + '=([0-9.]+)')
    if ($m.Success) { return [double]$m.Groups[1].Value }
    return $null
}

function Get-StatTime {
    param([string]$Line)
    # 日志时间戳形如 2026-10-23T17:02:16.103989Z，按 UTC 解析。
    $m = [regex]::Match($Line, '^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+Z)')
    if (-not $m.Success) { return $null }
    return [datetime]::Parse($m.Groups[1].Value).ToUniversalTime()
}

if (-not (Test-Path -LiteralPath $LogPath)) {
    throw "找不到日志：$LogPath（先启动 specter 并点开屏幕监控）"
}

Write-Host '=== 运行环境 ===' -ForegroundColor Cyan
$sessionName = $env:SESSIONNAME
if ($sessionName) { Write-Host "会话：$sessionName" }
$isRdp = $sessionName -like 'RDP*'
if ($isRdp) {
    Write-Host '当前是远程桌面会话：采集源为虚拟显示器，帧率受其刷新率限制。' -ForegroundColor Yellow
}
Get-CimInstance Win32_VideoController |
    Select-Object Name, CurrentHorizontalResolution, CurrentVerticalResolution, CurrentRefreshRate |
    Format-Table -AutoSize |
    Out-Host

# 取采样起点：用采样开始时刻最新的一条统计作为基线。
$startLines = Read-LogLines $LogPath
$startStats = @($startLines | Where-Object { $_ -like '*encode_fps=*' })
if ($startStats.Count -eq 0) {
    throw '日志里没有编码统计行：屏幕流还没启动，先在 master 点开屏幕监控。'
}
$startLine = $startStats[-1]
$startTime = Get-StatTime $startLine
if ($null -eq $startTime) { throw '无法解析统计行时间戳。' }

Write-Host ''
Write-Host "采样 $Seconds 秒，请保持画面有变化（动画/拖动窗口）……" -ForegroundColor Cyan
Start-Sleep -Seconds $Seconds

$endLines = Read-LogLines $LogPath
$endStats = @($endLines | Where-Object { $_ -like '*encode_fps=*' })
if ($endStats.Count -eq 0) { throw '采样期间没有新的统计行：推流可能已停止。' }
$endLine = $endStats[-1]
$endTime = Get-StatTime $endLine
if ($null -eq $endTime) { throw '无法解析结束统计行时间戳。' }

$elapsed = ($endTime - $startTime).TotalSeconds
if ($elapsed -le 0) { throw '采样窗口无效（时间戳未推进），请调大 -Seconds。' }

# 用累计值差值算真实平均，比日志里的瞬时窗口更稳。
$frames = (Get-StatField $endLine 'submitted') - (Get-StatField $startLine 'submitted')
$captures = (Get-StatField $endLine 'captured_frames') - (Get-StatField $startLine 'captured_frames')
$pumps = (Get-StatField $endLine 'pump_calls') - (Get-StatField $startLine 'pump_calls')

$avgEncodeFps = $frames / $elapsed
$avgPumpFps = $pumps / $elapsed
$avgCaptureFps = $captures / $elapsed

Write-Host ''
Write-Host '=== 采样结果 ===' -ForegroundColor Cyan
Write-Host ("采样窗口：{0:N1} 秒" -f $elapsed)
Write-Host ("平均编码帧率：{0:N2} fps" -f $avgEncodeFps)
Write-Host ("平均采集帧率：{0:N2} fps" -f $avgCaptureFps)
Write-Host ("平均节拍频率：{0:N2} 次/秒" -f $avgPumpFps)
Write-Host ''
Write-Host '--- 结束时各段单帧耗时（毫秒）---'
foreach ($name in 'submit_ms', 'copy_back_ms', 'poll_ms', 'pump_ms', 'send_ms') {
    $value = Get-StatField $endLine $name
    if ($null -ne $value) { Write-Host ("  {0,-14} {1,8:N2}" -f $name, $value) }
}
foreach ($name in 'in_flight', 'dropped', 'dropped_keyframes', 'submit_rejected', 'skipped_frames') {
    $value = Get-StatField $endLine $name
    if ($null -ne $value) { Write-Host ("  {0,-14} {1,8:N0}" -f $name, $value) }
}

Write-Host ''
Write-Host '=== 判据 ===' -ForegroundColor Cyan
$inFlight = Get-StatField $endLine 'in_flight'
$dropped = Get-StatField $endLine 'dropped'
$failed = $false

if ($inFlight -eq 0 -and $dropped -eq 0) {
    Write-Host '[通过] 编码器无积压、无丢帧（in_flight=0, dropped=0）' -ForegroundColor Green
} else {
    Write-Host ("[不通过] 编码器有积压或丢帧（in_flight={0}, dropped={1}）" -f $inFlight, $dropped) -ForegroundColor Red
    $failed = $true
}

if ($avgPumpFps -ge $TARGET_PUMP_FPS) {
    Write-Host ("[通过] 节拍器达标（{0:N2} >= {1:N0} 次/秒）" -f $avgPumpFps, $TARGET_PUMP_FPS) -ForegroundColor Green
} else {
    Write-Host ("[不通过] 节拍器偏慢（{0:N2} < {1:N0} 次/秒）" -f $avgPumpFps, $TARGET_PUMP_FPS) -ForegroundColor Red
    $failed = $true
}

if ($avgEncodeFps -ge $TARGET_ENCODE_FPS) {
    Write-Host ("[通过] 编码帧率达标（{0:N2} >= {1:N0} fps）" -f $avgEncodeFps, $TARGET_ENCODE_FPS) -ForegroundColor Green
} else {
    $hint = '画面变化不足或采集源受限'
    if ($isRdp) { $hint = '当前为 RDP 会话，属预期限制；请在物理控制台重测' }
    Write-Host ("[不通过] 编码帧率偏低（{0:N2} < {1:N0} fps）：{2}" -f $avgEncodeFps, $TARGET_ENCODE_FPS, $hint) -ForegroundColor Red
    $failed = $true
}

Write-Host ''
if ($failed) {
    Write-Host '结论：未达标。' -ForegroundColor Red
    exit 1
}
Write-Host '结论：达标。' -ForegroundColor Green
exit 0