# AI 子系统安全说明

> **v2 状态说明（2026-11-12）**：本文成文于多进程 v1 时期。v2 已砍掉 MCP 整组
> （`mcp/`、`mcp_stdio.rs`、`ai/tools/mcp_client.rs`）、REST/WS 接口面、RBAC 与
> operator 概念、`client-cli`。文中涉及这些模块的章节仅保留作威胁模型参考，
> 不再对应当前代码；AI 工具执行、确认流、预算、记忆、密钥管理的分析仍然有效。

本文只描述**当前代码已经实现**的行为。所有结论都附 `文件:行号`，方便复核。
v1 规划稿（已删，原文见 git 历史）里尚未落地的设计，本文不当作既有能力。

覆盖范围：

| 层 | 主要文件 |
| --- | --- |
| 配置 | `common/src/config/ai.rs` |
| 团队服务 AI 运行时 | `teamserver/src/ai/run.rs`、`agent_loop.rs`、`confirm.rs`、`tools/mcp_client.rs`、`results.rs` |
| HTTP 面 | `teamserver/src/api/mod.rs`、`teamserver/src/api/auth/authorization.rs` |
| 预算 | `ai-core/src/budget.rs`、`ai-core/src/stop_reason.rs` |
| 密钥与库 | `teamserver/src/main.rs`、`teamserver/src/database/crypto.rs` |
| 外部集成 | 已砍（v2 无 MCP，见 D67） |
| 操作员工件 | `client-cli/src/cli/audit.rs` |

---

## 1. 威胁模型

### 1.1 谁能调用 AI

AI 路由挂在 `/api/v1` 之下（`teamserver/src/api/mod.rs:82-100`），复用同一套会话鉴权。
各接口的实参类型决定了权限边界：

| 接口 | 行号 | 访问类型 | Admin | Operator | Analyst |
| --- | --- | --- | --- | --- | --- |
| `POST /ai/runs`（发起 run） | `api/mod.rs:116` | `TaskAgentApiAccess` | 可 | 可 | 拒绝 |
| `POST /ai/runs/{id}/confirm` | `api/mod.rs:337` | `TaskAgentApiAccess` | 可 | 可 | 拒绝 |
| `POST /ai/knowledge` | `api/mod.rs:545` | `TaskAgentApiAccess` | 可 | 可 | 拒绝 |
| `POST /ai/memory` | `api/mod.rs:694` | `TaskAgentApiAccess` | 可 | 可 | 拒绝 |
| `POST /ai/sessions/{id}/distill` | `api/mod.rs:856` | `TaskAgentApiAccess` | 可 | 可 | 拒绝 |
| `GET /ai/knowledge` | `api/mod.rs:526` | `ReadApiAccess` | 可 | 可 | 可 |
| `GET /ai/memory/export` | `api/mod.rs` 导出组 | `ReadApiAccess` | 可 | 可 | 可 |

角色到权限的映射只有一张表（`api/auth/authorization.rs:107-118`）：

| 角色 | 权限集合 |
| --- | --- |
| Admin | Read / TaskAgents / ManageListeners / Admin（全量） |
| Operator | Read / TaskAgents / ManageListeners |
| Analyst | 仅 Read |

由此得到两条硬结论：

1. **Analyst 能读、不能写。** 可以看 AI run 结果、事件流、知识与记忆、审计日志，但发不起 run，改不了知识库和记忆。
2. **能发起 run 就等于能以 teamserver 进程的身份执行工具。** AI 不是独立账号，它借用发起者的权限去读结果库、读屏幕、跑外部 MCP；审计里的操作者是发起 run 的人。

### 1.2 AI 能碰什么

AI 的工具面由内置工具表与外部 MCP 两部分组成，另有 deep 档的白名单（见 7.2）。
外部 MCP 的信任边界单独规定：

- 每个 server 有 `risk` 字段，取值 `confirm / danger / disabled`，默认 `confirm`（`common/src/config/ai.rs:184-186`）。
- 未知取值一律归一成 `confirm`，宁严不宽（`teamserver/src/ai/tools/mcp_client.rs:341-349`）。
- `disabled` 的 server 在工具发现阶段直接跳过（`mcp_client.rs:572`），调用阶段返回 `MCP_SERVER_DISABLED`（`mcp_client.rs:691-694`）。
- `danger` 不改变审批粒度，只是把摘要标成高危（`mcp_client.rs:758-770`）。
- 调用审计只记参数**名**，不记参数值（`mcp_client.rs:67`、`mcp_client.rs:69`；测试 `audit_records_parameter_names_only`）。

也就是说：接一个外部 MCP server 等于把一段第三方代码放进 teamserver 进程的能力范围。默认 `confirm` 只能保证"每次调用都要人点一下"，不能保证这个 server 本身可信。

---

## 2. 审批模型

### 2.1 只有一档风险

`teamserver/src/ai/confirm.rs:29` 只定义了一个风险等级常量：

```rust
pub const RISK_CRITICAL: &str = "critical";
```

全仓库没有第二档。v1 规划稿（已删）写的 read / confirm / danger 三档、以及"输入目标标识二次确认"，**在当前实现里不存在**。本文按实现描述：命中危险片段即标 `critical` 并挂起等一次确认令牌。

### 2.2 危险片段表不是安全边界

`confirm.rs:48-53` 的原话（这段必须原样理解）：

> 危险命令片段表：`(匹配片段, 中文说明)`。全部按小写子串匹配，只用于减少手滑，不是安全边界：`rm -r -f`、`find -delete`、`shutil.rmtree()` 以及变量拼接都能绕过。命中只代表需要提醒操作员核对，未命中不代表命令安全；真正的约束来自发起者角色、进程权限、审计记录和部署隔离。

配套事实：

| 项 | 位置 | 值 |
| --- | --- | --- |
| 命令片段表 | `confirm.rs:54-101` | 46 条，小写子串匹配 |
| API 命令表 | `confirm.rs:107-122` | 14 条 |
| 判定入口 | `confirm.rs:232` | `assess_command` |
| 截图直通 | `confirm.rs:234` | `command=screenshot` 直接放行 |
| 匹配方式 | `confirm.rs:239` | 转小写后 `contains` |
| 批准缓存键 | `confirm.rs:250` | `agent_exec:<命中模式>` |

`confirm.rs:107-122` 的 14 条 API 命令全文：
`agent.kill`、`listener.stop`、`listener.delete`、`listener.set_access`、`operator.create`、`operator.delete`、`operator.set_role`、`operator.set_agent_groups`、`operator.logout`、`audit.purge`、`payload.build`、`payload.delete`、`payload_cache.flush`、`payload-cache.flush`。

### 2.3 一次性确认令牌

| 项 | 位置 | 值 |
| --- | --- | --- |
| 令牌有效期 | `confirm.rs:23` | `CONFIRM_TOKEN_TTL_SECS = 60` 秒 |
| 等待超时 | `confirm.rs:26` | `CONFIRM_WAIT_SECS = 120` 秒，超时按取消处理 |
| 参数摘要 | `confirm.rs:267` | `serde_json::to_vec` 后 SHA-256 |
| 批量签名范围 | `confirm.rs:324-327` | `工具#参数哈希;…` 按顺序入签，subject 固定 `"batch"` |

令牌形态见 `confirm.rs:7-9` 的文档注释：无状态 `HMAC-SHA256(server_secret, run_id | tool | params_hash | operator | exp)`；服务端只在 run 挂起期间保存待确认调用，不落长期凭据。

推论：

- 令牌与具体参数绑定。同一命令改一个字符，摘要就变，旧令牌失效。
- 令牌 60 秒过期，等待 120 秒后 run 侧按取消收尾，不会无限挂起。
- 确认是**逐次**的，不是"这个工具永久放行"。`confirm.rs:250` 的共享批准键只作用于同一 `agent_exec` 模式，且仍受上述 TTL 约束。

---

## 3. 密钥

### 3.1 主密钥文件

`teamserver/src/main.rs` 的启动流程：

| 项 | 位置 | 行为 |
| --- | --- | --- |
| 默认库路径 | `main.rs:452-458` | profile 文件名改扩展名为 `.sqlite` |
| 密钥文件路径 | `main.rs:471` | 同目录 `<db 文件名>.key` |
| Unix 权限校验 | `main.rs:475-489` | 必须是 `0600`，否则 `anyhow::ensure!` 拒绝启动并提示 `chmod 600` |
| 长度校验 | `main.rs:493-507` | 严格 32 字节；多一个字节即 bail：`contains more than 32 bytes — it may be corrupt or tampered with` |

`main.rs:460-465` 的设计原话：

> The key file stores exactly 32 raw bytes with mode 0600. It must exist on the same host as the teamserver process but at a different path from the SQLite database so that exfiltrating the `.sqlite` file alone is not sufficient to decrypt agent session keys.

运维含义：备份数据库时必须**分开**处理 `.sqlite` 与 `.key`。两者放同一个备份桶，等于把加密还原成明文。

### 3.2 列加密范围

`teamserver/src/database/crypto.rs`：

| 项 | 位置 | 值 |
| --- | --- | --- |
| nonce 长度 | `crypto.rs:21` | `NONCE_LEN = 12` |
| 最短密文 | `crypto.rs:23` | `MIN_CIPHERTEXT_LEN = 28`（12 nonce + 16 tag） |
| 存储格式 | `crypto.rs:7-12` | `base64(nonce[12] || ciphertext || tag[16])`，AES-256-GCM |
| 解密失败文案 | `crypto.rs:35-37` | 明确提示"主密钥错误或数据被篡改" |

**范围必须说清**：列加密目前只覆盖 `ts_agents` 里的 agent 会话密钥（key / IV）。
AI 相关的表——`ts_ai_runs`、`ts_ai_run_events`、`ts_ai_knowledge`、`ts_ai_memory`、`ts_ai_tool_calls`、`ts_ai_pending`、`ts_ai_chat_sessions`——**是明文**。不要把这个能力描述成"全库加密"。

### 3.3 模型供应商密钥

解析顺序（`teamserver/src/ai/run.rs:1090-1126`）：

1. 非空环境变量（字段 `api_key_env`）优先；
2. 否则读 `api_key_file`。

文件格式支持三种写法：裸 key、`KEY=VALUE`、`export KEY=VALUE`；`#` 注释与空行跳过；值会去掉成对的单双引号。
错误信息只提变量名或文件路径，**不回显密钥内容**。

相关配置字段（`common/src/config/ai.rs`）：
`AiProviderConfig` 含 `id / label / kind / base_url / api_key_env / api_key_file / models / default_model / max_tokens / context_window_tokens / output_reserve_tokens / input_price_per_million / output_price_per_million / cached_input_price_per_million`；
`AiConfig` 顶层含 `required / provider / base_url / model / api_key_env / api_key_file / default_provider / providers[] / max_tokens / max_tool_rounds / run_timeout_sec / auto_distill / context_tier / max_context_tokens / max_run_cost_usd / max_run_tokens / context_keep_messages / inline_limit_bytes / result_page_bytes / mcp_servers[]`。

---

## 4. 审计

### 4.1 落 `ts_audit_log` 的 AI 事件只有四条

| 动作 | 位置 | `target_kind` | 落库字段 |
| --- | --- | --- | --- |
| `ai.memory.written` | `teamserver/src/ai/run.rs:1737-1762` | `ai_memory` | scope / scope_key / title / source / trust（**不落正文**） |
| `ai.memory.deleted` | `run.rs:1780-1800` | `ai_memory` | scope / scope_key / id |
| `ai.skill.inject` | `run.rs:2737-2755` | `ai_run` | 名字 / 版本 / 哈希 |
| `ai.mcp.call` | `ai/tools/mcp_client.rs:67`、`mcp_client.rs:69` | `ai_mcp` | 参数**名**集合，值一律不落 |

`run.rs:2737` 的注释说明了为什么不落正文：

> 不落正文，避免把操作知识复制进审计库

表结构（`teamserver/migrations/20260309183500_init.sql:62-70`）：

```sql
CREATE TABLE IF NOT EXISTS ts_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor TEXT NOT NULL, action TEXT NOT NULL,
    target_kind TEXT NOT NULL, target_id TEXT,
    details TEXT, occurred_at TEXT NOT NULL);
```

### 4.2 不进审计表的动作

以下内容只落 AI 自己的运行表，**不会出现在 `log list` 里**：

| 数据 | 落表 | 迁移文件 |
| --- | --- | --- |
| run 启动 / 取消 / 确认 / 拒绝 | `ts_ai_runs` | `20261028110000_ai_runs.sql:5` |
| 事件流（逐条消息、工具调用过程） | `ts_ai_run_events` | `20261028110000_ai_runs.sql:30` |
| 待确认调用 | `ts_ai_pending` | `20261028110000_ai_runs.sql:38` |
| 每次工具调用明细 | `ts_ai_tool_calls` | `20261028120000_ai_tool_calls.sql:5` |

这条区分很重要：如果操作员想复核"AI 到底跑过哪条命令"，答案在 `ts_ai_tool_calls` / `ts_ai_run_events`，不在审计日志。审计表只回答"谁改了记忆、谁改了知识注入、谁调了外部 MCP"。

---

## 5. 数据目录与加密

### 5.1 位置

全部 AI 表都在主库内，没有独立数据库文件：

| 表 | 迁移 |
| --- | --- |
| `ts_ai_runs` / `ts_ai_run_events` / `ts_ai_pending` | `20261028110000_ai_runs.sql` |
| `ts_ai_tool_calls` | `20261028120000_ai_tool_calls.sql` |
| `ts_ai_knowledge` | `20261027110000_ai_knowledge.sql` |
| `ts_ai_memory` | `20261110100000_ai_memory.sql` |

`ts_ai_knowledge` 字段：`id, session_id, kind, title, content, tags, created_at, updated_at`；`title` 上有唯一索引（同标题更新而不追加），另有 `updated_at DESC` 索引。

`ts_ai_memory` 字段：`scope(run/agent/engagement) / scope_key / agent_id / title / content / source(tool|user|skill) / trust(trusted|untrusted) / created_at / updated_at / expires_at(0=不过期)`；索引为 `(scope, scope_key, updated_at DESC)` 与 `expires_at`。

### 5.2 加密现状

- 主库文件本身不加密；保护手段是文件系统权限 + 分离存放的 32 字节主密钥（见 3.1）。
- 列级加密只覆盖 agent 会话密钥（见 3.2）。
- 知识、记忆、run 记录、工具调用参数、审计详情均为明文。
- 因此磁盘被整盘拷贝时，上述内容等价于泄露；主密钥只保护 agent 会话密钥那一列。

### 5.3 结果库

`teamserver/src/ai/results.rs`：

- 纯内存，不落盘（`results.rs:6-7` 注释）。
- 句柄格式 `rc://result/<16 hex>`。
- `MAX_STORED_RESULTS = 256`，FIFO 淘汰。
- 默认页 16 KiB，单页上限 256 KiB（`results.rs:29-31`）。

推论：进程重启后大结果不可恢复；不要把唯一副本留在结果库里，需要留存就下载到文件。

---

## 6. 开关与回滚

只能用真实存在的字段。规划稿里的 `ai.knowledge`、`ai.deep_context`、`ai.memory_write` **不存在**，写了不生效。

### 6.1 逐项关闭

| 目标 | 做法 | 依据 |
| --- | --- | --- |
| 整个 AI 子系统不启用 | 删掉 profile 里的 `[Ai]` 整段，或 `Required = false` | `common/src/config/ai.rs` 顶层字段 |
| 不让 AI 调外部 MCP | `McpServers = []` | `AiConfig.mcp_servers` |
| 单个 MCP 停用 | 该 server 的 `risk = "disabled"` | `mcp_client.rs:572` 发现阶段跳过；`:691-694` 调用拒绝 |
| 收紧上下文 | `ContextTier = "standard"`（128k） | `ai-core/src/budget.rs:27` |
| 收紧单轮工具数 | 降 `MaxToolRounds`（默认 40） | `common/src/config/ai.rs:254-304` |
| 收紧单轮时长 | 降 `RunTimeoutSec`（默认 1800） | 同上 |
| 关掉自动知识蒸馏 | `AutoDistill = false` | 同上 |

默认值参考（`common/src/config/ai.rs:254-304`）：
`max_tokens=8192`、`max_tool_rounds=40`、`run_timeout_sec=1800`、`auto_distill=true`、`context_tier="standard"`、`max_context_tokens=1_000_000`、`max_run_tokens=200_000`、`context_keep_messages=4`、`inline_limit_bytes=16 KiB`、`result_page_bytes=16 KiB`。

### 6.2 回滚路径

1. 改 profile → 重启 teamserver。AI 配置只在启动时读，运行中改文件不生效。
2. 已产生的 run 记录、知识、记忆不需要清理即可停用；它们只是数据，不参与启动。
3. 需要彻底清除知识/记忆时按表删：`ts_ai_knowledge`、`ts_ai_memory`；删除动作本身会写 `ai.memory.deleted` 审计（`run.rs:1780-1800`）。

---

## 7. 预算与费用护栏

### 7.1 三档预算

`ai-core/src/budget.rs` 常量：

| 项 | 位置 | 值 |
| --- | --- | --- |
| CJK 折算 | `budget.rs:21` | 1 token / 字 |
| 单条消息开销 | `budget.rs:23` | 4 token |
| 接近上限阈值 | `budget.rs:25` | `NEAR_LIMIT_PERCENT = 80` |
| STANDARD | `budget.rs:27` | `128_000` |
| EXTENDED | `budget.rs:29` | `400_000` |
| DEEP | `budget.rs:31` | `1_000_000` |
| 安全余量 | `budget.rs:33` | `4_000` |

实际预算（`teamserver/src/ai/run.rs:1931-1940`）取三层的最小值：
`min(协议能力, profile.ContextWindowTokens, MaxContextTokens)`，再经 `effective_input_budget(tier, window, output_reserve)` 收口。
**任何一层都只能收窄，不能放大**，所以把 `MaxContextTokens` 调大不会突破模型本身的能力。

### 7.2 deep 档的额外约束

- 每次 `start` 都要重新确认：`run.rs:1917-1920`，未确认返回 `AiRunError::DeepNotConfirmed`。注释原话是"deep 是每次 start 都要重新确认的动作：不按 run 计数，也不跨调用记忆"。
- deep 是只读档：`run.rs:1986` 置 `deep_read_only = tier == Deep`。
- 白名单只有四个工具（`ai/agent_loop.rs:543-551`）：`workspace_read_file / result_read / screen_read / memory_search`。
- 越界拒绝码 `DEEP_READ_ONLY`，回填给模型而不是崩掉 run（`agent_loop.rs:392-403`）。
- 外部 MCP 工具在 deep 档一律按可写处理，不做动态推断（`agent_loop.rs:541-542` 注释）。
- 预算耗尽统一收尾为 `StopReason::BudgetExhausted`（`ai-core/src/stop_reason.rs:32`）。

### 7.3 费用闸门

`run.rs:1970-1983`：三个单价（input / output / cached input）全为空时，`Pricing::new(0,0,0)`，费用闸门恒为 0，只统计 token。
也就是说：**不填单价，`MaxRunCostUsd` 不会拦任何东西**。要靠金额止损，必须在 provider 配置里填真实单价。

---

## 8. 操作员一页速查

### 8.1 看审计

`client-cli/src/cli/audit.rs` 提供的参数：

```
red-cell-cli log list [--operator X] [--action X] [--agent ID]
                      [--since ISO8601] [--until ISO8601]
                      [--limit N（默认 100）] [--follow] [--max-failures N]
```

`--follow` 输出 JSON-Lines，Ctrl-C 结束；流式模式下过滤条件继续生效。

记住 4.2 的区分：这里看不到逐条命令，命令在 `ts_ai_tool_calls`。

### 8.2 接外部 MCP

`POST /mcp`，Streamable HTTP 无状态，协议版本 `2025-06-18`（兼容 `2025-03-26` / `2024-11-05`）。
`file_transfer` 请求体上限 8 MiB，普通 JSON-RPC 1 MiB；`GET /mcp` 返回 405。
鉴权与 `/api/v1` 相同：`x-api-key` / `Bearer` / `x-session-token`。
审计里的操作者是密钥对应账号，不会被记成 `ai`。
内置工具只有三个：`agent_exec` / `file_transfer` / `run_task`；资源 `agents://list`、`ai://runs/{runId}`。
v2 已整体砍除 MCP（D67），本节仅作历史记录。

### 8.3 外部 MCP 客户端限制

`ai/tools/mcp_client.rs`：

| 项 | 位置 | 值 |
| --- | --- | --- |
| 单行上限 | `mcp_client.rs:55` | `MAX_LINE_BYTES = 2 MiB` |
| 单 server 工具上限 | `mcp_client.rs:57` | `MAX_TOOLS_PER_SERVER = 200` |
| 默认调用超时 | `mcp_client.rs:61` | 30 秒 |
| 风险常量 | `mcp_client.rs:46-50` | `confirm / danger / disabled` |
| 未知值归一 | `mcp_client.rs:341-349` | 一律 `confirm` |

错误码：`MCP_SERVER_UNAVAILABLE / MCP_SERVER_DISABLED / MCP_TOOL_NOT_FOUND / MCP_ERROR / MCP_TOOL_ERROR`。

### 8.4 上线前自检清单

1. `.key` 文件与 `.sqlite` 分开备份？`ls -l` 确认权限 `0600`。
2. `[Ai]` 里的 `Required` 是否符合预期？设为 `true` 时配置缺失会导致启动失败。
3. provider 单价填了吗？没填则 `MaxRunCostUsd` 无效。
4. `McpServers` 里每个 server 的 `risk` 是 `confirm` 还是 `disabled`？确认没有把不可信 server 设成 `danger` 就以为"限制住了"——它只是标高危。
5. `ContextTier` 是否停在 `standard`？扩档需要显式动作。
6. 跑一次主路径后 `log list --action ai.mcp.call` 能否看到调用记录？看不到说明审计链路没通。

---

## 附：与规划文档的已知差异

| 规划 | 实现 |
| --- | --- |
| v1 规划稿（已删）三档 read/confirm/danger | 只有 `critical` 一档 + 一次性令牌（`confirm.rs:29`） |
| 规划中的"输入目标标识二次确认" | 未实现；确认粒度是一次调用 |
| `AI-KNOWLEDGE-PLAN.md §15` 的 `ai.knowledge` 等开关 | 不存在，配置里没有这些字段 |

以本文为准。规划文档只作背景阅读。