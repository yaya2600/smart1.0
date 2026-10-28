# `/mcp`：teamserver 自带的 MCP 端点

teamserver 在同一个进程里同时提供 C2 控制面和 MCP 服务，不需要另起 `red-cell-mcp`。
旧的独立 crate 已删除。

## 传输与鉴权

| 项 | 值 |
|---|---|
| 端点 | `POST https://<host>:50000/mcp` |
| 传输 | Streamable HTTP，无状态（不签发 `Mcp-Session-Id`） |
| 协议版本 | `2025-06-18`（兼容 `2025-03-26`、`2024-11-05`，回显客户端版本） |
| 请求体上限 | 8 MiB（普通 JSON-RPC 1 MiB；仅 `file_transfer` 放宽到 8 MiB） |
| 鉴权 | 与 `/api/v1` 完全相同：`x-api-key`、`Authorization: Bearer`、`x-session-token` 任选其一 |
| 审计 | 沿用 `/api/v1` 中间件，操作者就是密钥对应的账号，不会记成 `ai` |

`GET /mcp` 返回 405（本服务不做服务端主动推送）。

## 工具（只有 3 个）

| 工具 | 用途 | 关键参数 |
|---|---|---|
| `agent_exec` | 在 agent 上执行命令或脚本；`command=screenshot` 直接抓屏 | `agent`、`command` / `script`、`shell`、`timeout` |
| `file_transfer` | 上传 / 下载文件 | `agent`、`direction`、`remote_path`、`local_path` / `content_base64` |
| `run_task` | 把自然语言任务交给 teamserver 内置 AI | `action=start/status/cancel/confirm`、`instruction`、`run_id`、`token` |

资源：`agents://list`（agent 列表）、`ai://runs/{runId}`（AI 进度）。

## 客户端接法

### 1. Codex CLI（推荐）

teamserver 默认自签证书，直接配 HTTPS 会被拒。用 stdio 桥在本地终结 TLS：

```powershell
powershell -File scripts\register-mcp-host.ps1 -Token <API_KEY>
```

等价于：

```powershell
codex mcp add smartlink -- C:\Windows\System32\cmd.exe /d /s /c D:\claude\smart1.0\.tmp\ai-host\smartlink-logged.cmd
```

`mcp-stdio` 只做 stdio → `POST /mcp` 转发，MCP 语义全部在 teamserver 里，
不会出现两套实现。日志追加到 `logs/red-cell-mcp.log`。

### 2. Claude Desktop / 其它 stdio 客户端

```json
{
  "mcpServers": {
    "smartlink": {
      "command": "D:\\claude\\smart1.0\\target\\release\\red-cell.exe",
      "args": ["mcp-stdio", "--url", "https://47.109.103.59:50000/mcp",
               "--token", "<API_KEY>", "--insecure"]
    }
  }
}
```

### 3. 支持 HTTP 且能信任自签证书的客户端

```bash
curl -k https://47.109.103.59:50000/mcp \
  -H 'x-api-key: <API_KEY>' -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

## 已知限制

- 未配置 LLM 时，`run_task` 返回 `isError: true` + `AI_DISABLED`（这是工具错误，不是协议错误）。
  配置方法见 `docs/AI-SIMPLE-PLAN.md` 的 `[ai]` 段：`base_url`、`model`，
  密钥走环境变量 `RC_AI_API_KEY`。
- 无状态：`run_task` 的进度靠返回的 `run_id` 追，不靠 MCP 会话。