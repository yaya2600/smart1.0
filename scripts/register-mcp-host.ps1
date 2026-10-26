<#
用途：为当前 checkout 生成 stdio 包装脚本，并在 Codex CLI 里注册 SmartLink MCP server。

为什么要生成包装脚本：
1. Codex 0.164 在 Windows 上不会转发 stdio MCP server 的 stderr，需要 cmd 重定向落盘才能复盘调用链。
2. 实测批处理里用 %~dp0 / for 推导仓库根目录时，Codex 拉起后 server 会在 initialize 前退出
   （client 报 "connection closed: initialize response"）；改成绝对路径后稳定可用。
   因此这里把当前 checkout 的绝对路径直接写进生成的 .cmd，而不是提交一个通用的相对路径脚本。

生成物：<仓库>\.tmp\ai-host\<Name>-logged.cmd
日志：<仓库>\logs\red-cell-mcp.log（追加写）
#>
param(
    [string]$Server = 'https://47.109.103.59:50000',
    [Parameter(Mandatory = $true)][string]$Token,
    [Parameter(Mandatory = $true)][string]$Fingerprint,
    [string]$Name = 'smartlink',
    [string]$Operator = 'codex-mcp-host',
    [string]$ApprovalStore = '',
    [string]$LogPath = '',
    [string]$CodexExe = 'codex'
)

$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\debug\red-cell-mcp.exe'
if (-not (Test-Path -LiteralPath $exe)) {
    throw "找不到 $exe，请先执行 cargo build -p red-cell-mcp"
}
if (-not $ApprovalStore) { $ApprovalStore = Join-Path $root '.tmp\ai-host\approvals.jsonl' }
if (-not $LogPath) { $LogPath = Join-Path $root 'logs\red-cell-mcp.log' }

$logDir = Split-Path -Parent $LogPath
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$approvalDir = Split-Path -Parent $ApprovalStore
New-Item -ItemType Directory -Force -Path $approvalDir | Out-Null
$wrapDir = Join-Path $root '.tmp\ai-host'
New-Item -ItemType Directory -Force -Path $wrapDir | Out-Null

# 生成绝对路径包装脚本；必须 CRLF，cmd.exe 对 LF-only 批处理解析不稳。
$wrap = Join-Path $wrapDir "$Name-logged.cmd"
$lines = @('@echo off', 'setlocal', ('"' + $exe + '" 2>>"' + $LogPath + '"'))
$text = ($lines -join "`r`n") + "`r`n"
[System.IO.File]::WriteAllText($wrap, $text, (New-Object System.Text.UTF8Encoding($false)))

# 先删后加，避免旧配置残留导致指向不存在的路径。
& $CodexExe mcp remove $Name 2>$null | Out-Null
& $CodexExe mcp add $Name `
    --env "RED_CELL_SERVER=$Server" `
    --env "RED_CELL_TOKEN=$Token" `
    --env "RED_CELL_CERT_FINGERPRINT=$Fingerprint" `
    --env "RC_AI_APPROVAL_STORE=$ApprovalStore" `
    --env "RC_AI_OPERATOR=$Operator" `
    --env "RUST_LOG=debug" `
    -- C:\Windows\System32\cmd.exe /d /s /c $wrap
if ($LASTEXITCODE -ne 0) { throw "codex mcp add 失败，退出码 $LASTEXITCODE" }

Write-Output "wrapper=$wrap"
Write-Output "log=$LogPath"
Write-Output "approval_store=$ApprovalStore"
Write-Output "server=$Name"