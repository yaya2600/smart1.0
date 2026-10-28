# M0 MCP Host 实机验收记录（Codex CLI）

- 日期：2026-10-26（Asia/Shanghai）
- Host：Codex CLI `0.164.0-alpha.11.1`，MCP client 自报 `codex-mcp-client` / `Codex 0.164.0-alpha.11.1`
- Server：`D:\claude\smart1.0\target\debug\red-cell-mcp.exe`，SHA-256 `92F52D2FFB0218BFAA162CB85B2EFC94770AEDBFFC740B2F4DA257990BEA0986`
- Teamserver：`https://47.109.103.59:50000`（自签证书，SHA-256 指纹固定）
- 审批库：临时文件 `D:\claude\smart1.0\.tmp\ai-host\approvals.jsonl`，operator `codex-mcp-host-verify`
- 结论：**M0 通过**。6 个只读工具在真实 Host + 真实 teamserver 上全部调用成功；写工具首次调用只产生 pending 审批，未执行；验证后 teamserver 监听器仍只有 `http-archon` / `http-c2`。

## 1. Host 配置

配置由仓库脚本生成，避免把 token 和机器绝对路径固化进文档：

```powershell
pwsh -File scripts/register-mcp-host.ps1 `
  -Token <operator-api-token> `
  -Fingerprint C7F78CD422714BCA87701C3397746F8CC48AF74E0E46DCEFB0D5AAD38C8AB181 `
  -Operator codex-mcp-host-verify
```

脚本做三件事：

1. 生成 `.tmp/ai-host/smartlink-logged.cmd`，内容是**绝对路径**的 exe + stderr 重定向；
2. `codex mcp remove smartlink`（忽略不存在）；
3. `codex mcp add smartlink` 写入 teamserver 地址、token、证书指纹、审批库和 `RUST_LOG=debug`。

生成物示例（路径由脚本按当前 checkout 填充）：

```bat
@echo off
setlocal
"D:\claude\smart1.0\target\debug\red-cell-mcp.exe" 2>>"D:\claude\smart1.0\logs\red-cell-mcp.log"
```

`codex mcp get smartlink` 输出（脱敏）：

```text
smartlink
  enabled: true
  transport: stdio
  command: C:\Windows\System32\cmd.exe
  args: /d /s /c D:\claude\smart1.0\.tmp\ai-host\smartlink-logged.cmd
  cwd: -
  env: RC_AI_APPROVAL_STORE=*****, RC_AI_OPERATOR=*****, RED_CELL_CERT_FINGERPRINT=*****, RED_CELL_SERVER=*****, RED_CELL_TOKEN=*****, RUST_LOG=*****
```

### 为什么需要 cmd 包装

Codex 0.164 不会把 stdio MCP server 的 stderr 转发到 Host 日志。包装脚本只把 stderr 追加到 `logs/red-cell-mcp.log`，stdout（JSON-RPC）原样交给 Host。

### 为什么包装脚本里必须写绝对路径（重要坑）

实测在批处理里用 `%~dp0` / `for` 推导仓库根目录时，Codex 拉起后 server 会在 `initialize` 前退出，Host 报：

```text
MCP server startup failed server_name="smartlink"
error=handshaking with MCP server failed: connection closed: initialize response
```

同一个脚本用 PowerShell 管道手工喂 `initialize` 却能正常握手，说明不是 server 或换行问题，而是 Host 启动批处理时 `%0` 的解析环境不同。改成绝对路径后稳定可用。**不要把它改回相对路径推导。**

## 2. 只读调用链

命令：

```powershell
codex exec --ephemeral --json --dangerously-bypass-approvals-and-sandbox `
  -C D:\claude\smart1.0 "<只读验收 prompt>"
```

说明：非交互 Codex 默认对 MCP 工具要求交互审批（`approval policy is never` 会直接拒绝 `tools/call`）；`--dangerously-bypass-approvals-and-sandbox` 只用于本机一次性验收，目的是让 Host 真正发起 `tools/call`，不改变 red-cell-mcp 自身的审批逻辑。

证据文件：

- `.tmp/ai-host/codex-exec-m0-final3.jsonl`，SHA-256 `C1469030869B8FADD8E6900C7C2E0AADB185D8B7C58E839215DAF59B53825C31`
- `.tmp/ai-host/red-cell-mcp-readonly-final3.log`，SHA-256 `3F543ABC45A8226D612F74732F6380D970C3BE289AC1C86B035EBDC4F5E108FC`

结果：

| 工具 | 结果 | 关键返回 |
|---|---|---|
| `smartlink_status` | ok=true | `health.status=ok`，`agents.total=19`，`listeners.running=2`，`operator.role=Admin` |
| `agent_list` | ok=true | 返回 5 条，`total=19`，`truncated=true` |
| `agent_show` | ok=true（第二次） | `06CD91F6` → AgentID `114135542`，Demon，Windows 10，已退出 |
| `agent_output` | ok=true | 5 条输出，`next_since=817`，`truncated=false` |
| `audit_list` | ok=true | 5 条，`total=8392`，`truncated=true` |
| `approval_status`（不存在 id） | ok=false，`NOT_FOUND` | 预期负向 |

Server 日志关键行：

```text
INFO 处理 initialize client_info=Some(Object {"name": String("codex-mcp-client"), "title": String("Codex"), "version": String("0.164.0-alpha.11.1")})
INFO 处理 tools/list tool_count=12
INFO MCP 工具调用开始 tool="smartlink_status"
INFO MCP 工具调用成功 tool="smartlink_status" duration_ms=179 truncated=false
INFO MCP 工具调用开始 tool="agent_list"
INFO MCP 工具调用成功 tool="agent_list" duration_ms=32 truncated=true
INFO MCP 工具调用开始 tool="agent_show"
INFO MCP 工具调用成功 tool="agent_show" duration_ms=25 truncated=false
INFO MCP 工具调用开始 tool="agent_output"
INFO MCP 工具调用成功 tool="agent_output" duration_ms=26 truncated=false
INFO MCP 工具调用开始 tool="audit_list"
INFO MCP 工具调用成功 tool="audit_list" duration_ms=26 truncated=true
INFO MCP 工具调用开始 tool="approval_status"
WARN MCP 工具调用失败 tool="approval_status" code="NOT_FOUND" duration_ms=0 审批记录 m0-nonexistent 不存在
```

完整调用链可按时间戳复盘：`initialize` → `tools/list` → 6 次 `tools/call` → 每次对应一条 REST/TLS 连接与结果。

### 已知摩擦：AgentID 编码

`agent_list` 返回的 `AgentID` 是十进制（例如 `114135542`）。把它原样传给 `agent_show` 会被拒绝：

```text
WARN MCP 工具调用失败 tool="agent_show" code="INVALID_ARGS"
agent_id "114135542" 不是合法的 32 位十六进制 ID（可带 0x 前缀）
```

改用十六进制字符串 `06CD91F6` 即成功。工具描述里“与 agent_list 返回的 AgentID 同一编码”与实现不一致，已单独记 issue 跟踪；验收本身不阻塞。

2026-10-28 已修（issue `6zmz3`）：旧的 `agent_show` 工具已随 `red-cell-mcp` 移除，现统一走 `session_api` 的 `agent.show`。`coerce_agent_id`（`teamserver/src/ai/tools/mod.rs`）把 JSON 数字和纯数字字符串都按十进制转成 8 位十六进制；`0x` 前缀或含 a-f 的按十六进制。8 位纯数字若要按十六进制解释，必须显式写 `0x` 前缀。

## 3. 写操作审批门禁

证据文件：

- `.tmp/ai-host/codex-exec-m0-write-gate2.jsonl`，SHA-256 `08FC9FF2460F6839ADB1EED13ECAD8B0775EC9A6F13A9271B35F1C273185088E`
- `.tmp/ai-host/red-cell-mcp-write-gate2.log`，SHA-256 `5E9156FCC0DA9F24C0EDC8F8CB2C4A90426845F03D8CF02B7B7F0E4707689BB6`

结果：

```text
listener_control {"name":"m0-host-no-such-listener","action":"start"}
→ ok=false, code=APPROVAL_REQUIRED
  approval_id=apr_77eb68bfeff5cd47e70d73729f0518085df6fc7ad157436e
  args_sha256=90df8fdcf2216eb119cb7eda3a21c27eb79a0367006ff0e281d2b2581d2d32e7
  expires_at=2026-10-26T07:05:44Z
```

两次独立验收（06:53 与 07:03）对同一组参数得到相同的 `args_sha256`，说明审批绑定的是规范化后的参数，而不是随机数。

未批准、未重试、未执行。验证后 `listener list` 仍只有：

```text
http-archon  Running  http://0.0.0.0:50002
http-c2      Running  http://0.0.0.0:50001
```

## 4. 已观察到的兼容性注意

- Codex 0.164 请求 MCP 协议版本 `2025-06-18`，red-cell-mcp 回应 `2024-11-05`；Host 接受并完成后续调用。日志中有 WARN，但不影响本次验收。
- 本机同时启用了 `codex-redteam-runtime` 这个 MCP server。它的工具发现逻辑可能额外拉起一份同名 server，日志里会出现 `client_info.name = "codex-redteam-runtime"` 的 `initialize`；这不影响 Codex 自己的连接。需要干净日志时，可在验收命令上临时加 `-c mcp_servers.codex-redteam-runtime.enabled=false`。
- 写工具第一次调用创建审批后返回 `APPROVAL_REQUIRED`，这是当前 `docs/AI-OPERATOR-PLAN.md` §15.1 的完成定义；issue 原文里“写操作返回工具不存在”是 M0 早期表述，已被 M1 工具面取代。
- 本次未做 GUI 人工点击批准（用户要求以后再测）；GUI 验收脚本见 `%TEMP%\rc_gui_approval_check.py`，`tvwrp` / `wtn5s.9` 仍保持 open。

## 5. 复现步骤

1. 构建：`cargo build -p red-cell-mcp`；
2. 运行 `scripts/register-mcp-host.ps1` 注册 Host（见第 1 节）；
3. 清空 `logs/red-cell-mcp.log`；
4. 运行第 2 节命令；
5. 检查 Host JSONL 中 6 个 `mcp_tool_call` 均为 completed（`approval_status` 为预期 `NOT_FOUND`），且 server 日志包含 `initialize` / `tools/list` / 6 次工具调用；
6. 运行第 3 节写门禁命令，确认 `APPROVAL_REQUIRED`，且 `listener list` 无新增。