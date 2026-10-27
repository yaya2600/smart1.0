<#
用途：把一个 stdio-only 的 MCP 客户端（Codex CLI、Claude Desktop 等）接到 teamserver 的 `/mcp`。

为什么要包装脚本：
1. teamserver 默认自签证书，多数 MCP 客户端不接受；`red-cell mcp-stdio --insecure`
   在本地做 TLS 终结，客户端只看到普通 stdio，不需要信任证书。
2. Codex 0.164 在 Windows 上不转发 stdio MCP server 的 stderr，重定向到文件才能复盘调用链。
3. 批处理里用相对路径推导仓库根目录时 initialize 会提前退出，所以生成的 .cmd 写绝对路径。

生成物：<仓库>\.tmp\ai-host\<Name>-logged.cmd
日志：<仓库>\logs\red-cell-mcp.log（追加写）
#>
param(
    [string]$Server = 'https://47.109.103.59:50000',
    [Parameter(Mandatory = $true)][string]$Token,
    [string]$Name = 'smartlink',
    [string]$LogPath = '',
    [string]$CodexExe = 'codex',
    [ValidateSet('release', 'debug')][string]$Profile = 'release'
)

$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "target\$Profile\red-cell.exe"
if (-not (Test-Path -LiteralPath $exe)) {
    throw "找不到 $exe，请先执行 cargo build -p red-cell"
}
if (-not $LogPath) { $LogPath = Join-Path $root 'logs\red-cell-mcp.log' }

$logDir = Split-Path -Parent $LogPath
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$wrapDir = Join-Path $root '.tmp\ai-host'
New-Item -ItemType Directory -Force -Path $wrapDir | Out-Null

# `Server` 允许带或不带 /mcp 后缀，这里统一补齐。
$mcpUrl = $Server.TrimEnd('/')
if (-not $mcpUrl.EndsWith('/mcp')) { $mcpUrl = "$mcpUrl/mcp" }

# 生成绝对路径包装脚本；必须 CRLF，cmd.exe 对 LF-only 批处理解析不稳。
$wrap = Join-Path $wrapDir "$Name-logged.cmd"
$lines = @(
    '@echo off',
    'setlocal',
    ('"' + $exe + '" mcp-stdio --url "' + $mcpUrl + '" --token "' + $Token + '" --insecure 2>>"' + $LogPath + '"')
)
$text = ($lines -join "`r`n") + "`r`n"
[System.IO.File]::WriteAllText($wrap, $text, (New-Object System.Text.UTF8Encoding($false)))

# 先删后加，避免旧配置残留导致指向不存在的路径。
& $CodexExe mcp remove $Name 2>$null | Out-Null
& $CodexExe mcp add $Name -- C:\Windows\System32\cmd.exe /d /s /c $wrap
if ($LASTEXITCODE -ne 0) { throw "codex mcp add 失败，退出码 $LASTEXITCODE" }

Write-Output "wrapper=$wrap"
Write-Output "log=$LogPath"
Write-Output "mcp_url=$mcpUrl"
Write-Output "server=$Name"