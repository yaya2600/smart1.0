# SmartLink 内置 AI 操作员（简化版方案 v3）

- 日期：2026-10-27（v3：工具面从 3+8 收缩到 2+4，截图并入 exec）
- 状态：方案定稿，待实施
- 取代：`docs/AI-OPERATOR-PLAN.md` 的 M1–M6 审批体系（该文档已标记废弃）

## 0. 一句话

teamserver 自带模型，是唯一的「大脑」；master、Claude、Codex 都只是遥控器，负责发指令、收结果。

## 1. 需求（用户口径，原意保留）

1. **teamserver 必须配 LLM**，它自己拥有 AI，能自己干活。
2. master 只是界面，发个指令而已。
3. Claude / Codex 直连 `/mcp`，同样只是发送和接收指令。
4. `red-cell-mcp` 不要再单独存在，要和 teamserver 做到一起。
5. 工具不要那么多。
6. 所有操作记到操作者头上，不记到 AI 头上。
7. 不做审批体系、不做权限规则，完全信任。
8. 删除等危险操作在对话界面里就地确认。

## 2. 架构（一个二进制）

```
red-cell                       ← 唯一交付物，单 systemd unit
├── 默认子命令：teamserver
│   ├── C2 核心：agent / 任务 / listener / loot / audit      （不动）
│   ├── AI 大脑：provider 调用 + 会话 + 内部工具循环
│   ├── REST /api/v1/ai/*   +  SSE      ← master 用
│   └── /mcp（Streamable HTTP）          ← Claude / Codex 用
└── 子命令：mcp-stdio
    └── 只给「只支持 stdio」的客户端做桥，转发到 /mcp
```

`red-cell-mcp` 这个独立 crate **删除**，代码并入 `teamserver/src/mcp/`。
交付物仍然只有一个 `red-cell` 可执行文件，`mcp-stdio` 是它的子命令。

## 3. 三个入口，两种分工

| 入口 | 谁在思考 | 传输 |
|---|---|---|
| master 对话框 | **teamserver 自带 LLM** | REST + SSE |
| Claude / Codex（HTTP MCP） | **客户端自己** | `/mcp`，直接调 2 个工具 |
| Claude Desktop（只支持 stdio） | **客户端自己** | `red-cell mcp-stdio` → 本地 `/mcp` |

teamserver 侧仍然必须配 LLM：master 那条路、以及以后可能的无人值守任务都靠它。
MCP 客户端不走这个 LLM，它只是把 teamserver 当成一对「手」。

## 4. 对外 MCP 工具面：**2 个**

Claude / Codex 直连 `/mcp`，自己当大脑，直接调这两个工具干活。

| 工具 | 参数 | 作用 |
|---|---|---|
| `agent_exec` | `agent`、`command`、`shell?`、`script?`、`timeout?` | 在目标机执行命令或整段脚本（sh / bash / powershell / cmd），返回 stdout / stderr / exit_code；`screenshot` 是内建子模式，直接返回图片 |
| `file_transfer` | `agent`、`direction`（upload / download）、`remote_path`、`local_path?` / `content_base64?`、`max_bytes?` | 双向传输；下载默认返回 loot 路径，小于阈值时同时内联内容 |

**agent 发现不占工具名额**：MCP resource `agents://list` 返回当前在线 agent（AgentID、主机名、系统与版本、IP）。
客户端先读 resource 拿到 AgentID，再调工具。这样不用第 3 个工具。

为什么只留 2 个：

- 命令执行和脚本执行是一件事 → `agent_exec`（`command` 传一行，`script` 传多行）
- 上传和下载是一件事 → `file_transfer`（`direction` 区分）
- 截图不单独成工具 → 见 §5.1
- 服务端操作（杀 agent、开关监听器）不进 MCP → 见 §5.3

## 5. 工具取舍

### 5.1 截图为什么不做第三个工具

技术上用 `agent_exec` + `file_transfer` 能拼出来：

- Windows：`powershell -c "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; ... bmp.Save(...)"`
- Linux：需要目标机装了 `import`（ImageMagick）/ `scrot` / `grim`，并且有 `DISPLAY`

但代价明显：

| 问题 | 具体 |
|---|---|
| 无 GUI 直接废 | 服务器版 Linux 没有 `DISPLAY`，任何截图工具都失败——VPS 就是这种 |
| 体积 | 1920×1080 PNG 约 0.5–2 MB，走 exec stdout 必须 base64，一次几万 token |
| 代码没省 | 走 `file_transfer` 落到 loot 后，teamserver 仍要把 loot 读出来包成 image content block 给模型，这条路径一样要写 |
| 目标机依赖 | 等于要求操作员先给目标机装截图软件，而 agent 已经自带 2510 |

结论：截图做成 `agent_exec` 的返回形态——模型说「截图」→ 服务端路由到 agent 内建 `2510` → 返回 `image` content block。
**工具数仍是 2，能力不打折。**

### 5.2 原来那 9 个，逐个判

| 原工具 | 处置 | 理由 |
|---|---|---|
| `agent_exec` | **保留**，合并脚本执行 + 截图 | 核心 |
| `file_upload` / `file_download` | **合并**为 `file_transfer` | 同一件事两个方向 |
| `screenshot` | **并入** `agent_exec` | 见 5.1 |
| `agent_list` | **移出工具**，改为 MCP resource + 内部函数 | 选 agent 前读一次，不需要模型决策 |
| `agent_kill` | **仅内部** | `taskkill` 杀不掉 teamserver 的会话记录和 C2 通道，这是服务端动作 |
| `listener_control` | **仅内部** | 开/关的是服务端监听器，目标机上没有任何命令能替代 |
| `query` / `result_read` | **暂不做** | exec 结果直接返回；大结果用分页参数截断；loot 历史需要时再加 |

### 5.3 内部 4 个（teamserver 自带 LLM 用，不对外）

| 工具 | 为什么要 |
|---|---|
| `agent_exec` | 同对外 |
| `file_transfer` | 同对外 |
| `agent_kill` | master 里说「把 C99371F9 踢掉」，AI 得能删服务端会话 |
| `listener_control` | master 里说「把 443 那个监听器关了」，AI 得能开关服务端监听器 |

内部 4 个 ≠ 对外 4 个。Claude 用不到后两个：它没有 master 界面，删会话/关监听器这类运维动作留给人。

## 6. 一次任务怎么跑

两条路，共用同一份工具实现：

- **master 对话框**：teamserver 自带 LLM 规划 → 内部 4 个工具 → 结果回 SSE
- **Claude / Codex 直连 `/mcp`**：客户端自己规划 → 直接调 `agent_exec` / `file_transfer`

master 路径：

1. 入口收到自然语言
2. 起一个 run（内存态），分配 `run_id`
3. 组装 system prompt + 4 个内部工具 schema + 最近上下文
4. 模型规划 → 调工具 → 进程内执行（不走 HTTP）
5. 命中危险动作 → 挂起等确认（见 §7）
6. 循环直到模型给出结论，或触发轮次上限（默认 40）
7. 结果回给入口；全程事件写入审计，`operator` = 发起人

MCP 路径没有 run、没有服务端规划，每次工具调用就是一次等价于 REST 的直连。

## 7. 危险动作确认（唯一的闸门）

只对破坏性动作确认，其余直接执行。判据复用 `ai-core/src/command_risk.rs`。

| 需要确认 | 直接执行 |
|---|---|
| `agent_exec` 命中删除 / 格式化 / 关机 / 改启动项 / 停服务 / 杀进程 / 清日志 | 普通命令、`screenshot` |
| `agent_kill` | `file_transfer` |
| `listener_control` 的 stop | `listener_control` 的 start |

确认实现（无状态、不落库）：

- **master 路径**：循环挂起 → SSE 推 `confirm_request{run_id, 摘要, 风险}` → 用户点确认 → `POST /api/v1/ai/runs/{run_id}/confirm` → 继续。120 秒不点视为取消。
- **MCP 路径**：工具直接返回 `CONFIRM_REQUIRED` + `confirm_token` + 摘要；客户端把摘要转述给人，人同意后带 token 重调同一个工具。

令牌：`HMAC-SHA256(server_secret, run_id | tool | params_hash | operator | exp)`，60 秒过期，无存储、无队列、无数据库表。
## 8. 身份与审计

- 所有工具调用使用**发起请求的 operator 身份**
- 审计 `operator = <username>`，不新增 `actor_kind`
- master 登录谁，AI 的动作就记谁
- MCP 客户端用谁的 token，就记谁
- 不建 `ai` 操作员，不新增 RBAC 角色

## 9. 配置（LLM 必配）

```hcl
ai {
  required        = true                       # 缺 key 直接启动失败
  provider        = "openai"                   # openai | anthropic
  base_url        = "https://api.deepseek.com/v1"
  model           = "deepseek-chat"
  api_key_env     = "RC_AI_API_KEY"            # 密钥走环境变量，不落盘
  max_tokens      = 8192
  temperature     = 0.2
  max_tool_rounds = 40
  run_timeout_sec = 1800
}
```

`provider = "openai"` 覆盖 DeepSeek / 通义 / Kimi / vLLM / Ollama 等所有 OpenAI 兼容端点。

## 10. 与现有代码的关系

### 保留

| 位置 | 用途 |
|---|---|
| `teamserver/` C2 核心（REST / WS / agent 协议） | 完全不动 |
| `ai-core/src/context.rs`、`budget.rs`、`compress.rs`、`loop_guard.rs` | 上下文、预算、压缩、轮次护栏 |
| `ai-core/src/command_risk.rs` | 危险动作判据 |
| `ai-core/src/line_range.rs`、`glob.rs` | 大结果分页、批量上传 |

### 删除 / 停用

| 位置 | 处理 |
|---|---|
| `red-cell-mcp/`（整个 crate） | 代码并入 `teamserver/src/mcp/`，crate 删除 |
| `ai-core/src/approval.rs`（1384 行） | 删除 |
| `ai-core/src/permission_rules.rs`（685 行） | 删除 |
| `ai-core/src/scope.rs`（458 行） | 删除 |
| `ai-core/src/workspace.rs`（355 行） | 删除（不再限制上传源路径） |
| `master/src/pages/Approvals.tsx`、`AiOperator.tsx`、`components/ApprovalDialog.tsx` | 删除 |
| `client-cli ai approvals ...` | 删除 |

### 新增

| 位置 | 内容 |
|---|---|
| `teamserver/src/ai/mod.rs` | 模块入口 |
| `teamserver/src/ai/provider.rs` | OpenAI 兼容 + Anthropic，SSE 解析 |
| `teamserver/src/ai/run.rs` | run 状态机、会话、取消、超时 |
| `teamserver/src/ai/loop.rs` | 模型循环、轮次上限、危险拦截 |
| `teamserver/src/ai/tools/` | 4 个内部工具（exec / transfer / kill / listener） |
| `teamserver/src/ai/confirm.rs` | HMAC 确认令牌 |
| `teamserver/src/api/ai.rs` | `/api/v1/ai/runs`、`/runs/{id}`、`/runs/{id}/confirm`、`/runs/{id}/events` |
| `teamserver/src/mcp/mod.rs` | `/mcp` 端点，2 个工具 + `agents://list` resource |
| `teamserver/src/bin/mcp_stdio.rs` | `red-cell mcp-stdio` 子命令 |
| `master/src/pages/Chat.tsx` | 对话框界面 |
| `master/src/lib/aiChat.ts` | SSE 客户端 |

## 11. 实施计划

| 阶段 | 内容 | 工作量 | 验收 |
|---|---|---|---|
| **P0** | 内部工具下沉到 `teamserver/src/ai/tools/`，13 → 4 | 1 session | 4 个工具单测全绿，原有行为不回退 |
| **P1** | provider + run 状态机 + `/api/v1/ai/runs` + SSE | 1 session | curl 发一句话能跑完一轮并返回结果 |
| **P2** | 危险确认（判定 + 令牌 + 挂起恢复） | 0.5 session | `rm -rf` 必须确认，`id` 直接跑 |
| **P3** | `/mcp` 2 工具 + `agents://list` + `mcp-stdio` 子命令，删除 `red-cell-mcp` crate | 1 session | Codex CLI 连上只看到 2 个工具 |
| **P4** | master 对话框（流式、工具卡片、确认卡、停止） | 1 session | 一句话跑通完整链路 |

合计约 4.5 session。

## 12. 验收标准（真实 agent，不用 mock 顶）

1. master 输入「列出所有 agent 和它们的系统版本」→ 正确表格
2. master 输入「在 Debian 那台上执行 id」→ 真实 stdout
3. master 输入「下载 /etc/hostname」→ loot 里能看到
4. master 输入「杀掉 C99371F9」→ 弹确认 → 确认后 agent 消失
5. Codex CLI 连 `/mcp` → `tools/list` **只有 2 个** → `run_task("列出所有 agent")` 返回结果
6. `red-cell mcp-stdio` 能被 Claude Desktop 配起来并跑通
7. 审计里 `operator` 是登录账号，不是 `ai`
8. 拔掉 LLM key 重启 → 启动失败并给出明确错误
9. 让 agent 截图 → `agent_exec` 直接返回 image content，目标机不装任何截图软件

## 13. 明确不做

- 服务端审批队列、审批 UI、consent token 存储
- 权限规则文件、工作区限制、操作白名单
- AI 独立身份、独立 RBAC 角色
- 把内部工具全量暴露给外部客户端（对外固定 2 个）
- 多智能体编排
- 修改 Demon 协议

## 14. 风险（一句，不展开）

完全信任意味着任何拿到 operator token 的客户端都能删 agent、删文件、跑任意命令。这是既定设计，不设兜底。