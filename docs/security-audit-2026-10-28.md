# SmartLink 代码审计报告

- 审计日期：2026-10-28
- 审计基线：`main` @ `d0cc5e3`（工作区干净，与 origin 同步）
- 范围：`teamserver/`、`common/`、`client-cli/`、`client/`、`master/`（Tauri 2 + React）、`agent/phantom/`、`agent/specter/`；`agent/demon/` 为冻结的上游拷贝，仅做只读抽查
- 方法：静态阅读 + 路由/权限矩阵脚本比对 + 质量门产物（`.artifacts/clippy-audit.txt`、`.artifacts/clippy-lib.txt`、整改后 `.artifacts/clippy-all-current.txt`、`.artifacts/clippy-master-current.txt`）+ 前端 211 项单测基线
- 说明：审计当时未修改业务代码；整改结果见 §8 与 §12，整改后基线为 `main` 最新提交（`git log -1`）

## 1. 结论摘要

| 等级 | 数量 | 一句话 |
|---|---|---|
| P0 | 1 | 只读角色（Analyst）可通过 AI 接口在 teamserver 宿主机执行任意命令，RBAC 被完全绕过 |
| P1 | 3 | AI run 快照/事件与会话历史无归属校验；master 无 CSP 且本地文件接口可读写任意路径、密钥明文落盘 |
| P2 | 5 | 危险命令确认只是子串黑名单；上传无总量配额；MCP 单请求 64 MiB；`/ai/status` 无角色；lints 未覆盖三个 crate |
| P3 | 2 | 启动路径 `expect`；完整命令明文进日志 |

总体判断：**协议层与常规 REST 层的鉴权做得扎实**（统一中间件、常量时间比对、登录限流、SQL 全参数绑定、下载文件名清洗都验证过），问题集中在 **v0.3 新增的 AI 子系统**：它引入了一条不经 REST、因此也不经 RBAC 的本机执行通道，而入口端点又漏挂了权限守卫。这是本次审计唯一需要立即处理的阻断项。

## 2. P0 — AI 端点无 RBAC，只读账号可拿到宿主机 shell

### 现象

`teamserver/src/api/ai.rs` 的全部 10 个 handler 只取 `Extension<ApiIdentity>`（仅认证），没有任何 `ApiPermissionGuard`：

| 处理函数 | 行号 | 挂载守卫 |
|---|---|---|
| `start_run` | `ai.rs:65` | 无 |
| `get_run` | `ai.rs:111` | 无（连 identity 都没取） |
| `run_events` | `ai.rs:126` | 无 |
| `confirm_run` | `ai.rs:183` | 无 |
| `cancel_run` | `ai.rs:212` | 无 |
| `get_status` | `ai.rs:224` | 无 |
| `list_knowledge` | `ai.rs:257` | 无 |
| `insert_knowledge` | `ai.rs:275` | 无 |
| `delete_knowledge` | `ai.rs:305` | 无 |
| `distill_session` | `ai.rs:320` | 无 |

对照 `teamserver/src/api/auth/authorization.rs:116`：

```rust
OperatorRole::Analyst => matches!(permission, Permission::Read),
```

`start_run` 会进入 `AiRuntime::start`（`teamserver/src/ai/run.rs:1070`），模型可调用 `workspace_shell`：

- 工具注册：`teamserver/src/ai/tools/mod.rs:305-318`
- 实际执行：`teamserver/src/ai/tools/workspace.rs:57`、`:73-75`
  ```rust
  let mut child = Command::new("sh");
  child.arg("-c").arg(command).current_dir(&cwd)
  ```
- `cwd` 只做「目录存在」校验（`workspace.rs:283 resolve_existing_dir`），不限制在 workspace 内；命令本身无任何限制

### 影响

- 任何持有 **Analyst（只读）** API key 的人，都能以 teamserver 进程身份执行任意命令：读全部 agent 密钥、改数据库、装后门、横向到内网。
- 该通道不经过 `SessionApi`（REST），因此 `ApiPermissionGuard` 完全不会触发；AI 的另外 6 个工具走 REST，反而受 RBAC 约束，唯独 4 个 `workspace_*` 工具是"法外之地"。
- `get_status`、`get_run` 不取身份，说明这些端点在设计时就没考虑按角色区分。

### 复现（在已配置 LLM 的 teamserver 上）

```bash
curl -k -X POST "https://<TEAMSERVER>:50000/api/v1/ai/runs" \
  -H "x-api-key: <ANALYST_KEY>" \
  -H "content-type: application/json" \
  -d '{"instruction":"用 workspace_shell 执行 id; uname -a; cat /etc/shadow | head"}'
```

返回 `run_id` 后：

```bash
curl -k "https://<TEAMSERVER>:50000/api/v1/ai/runs/<RUN_ID>" -H "x-api-key: <ANALYST_KEY>"
```

事件流里即可看到命令 stdout。若担心模型"不听话"，可直接让它调用 `teamserver_api` 之外的 `workspace_shell`，系统提示词（`run.rs:1755-1768`）已明确授权该工具。

### 修复建议（按优先级）

1. **给 `ai.rs` 补守卫**：读接口 `get_run`/`run_events`/`list_knowledge` 用 `ReadApiAccess`；`start_run`/`confirm_run`/`cancel_run`/`insert_knowledge`/`delete_knowledge`/`distill_session` 用 `TaskAgentApiAccess`；如要更严，AI 相关写操作统一 `AdminApiAccess`。
2. **让工具权限跟随发起者角色**：`AiRuntime::start` 目前只收 `operator: String`，建议改为收 `(key_id, role)` 并放进 `ToolContext`；`call()` 在分发 `TOOL_WORKSPACE_*` 前校验 `role` 至少为 `Operator`（或新增 `Permission::Admin` 语义），否则返回 `PERMISSION_DENIED`。
3. **回归测试**：补一条集成测试，用 Analyst key 调 `/ai/runs` 断言 403；用 `workspace_shell` 断言被拒。
4. 注意：用户已明确要求"AI 全权、无审批、完全信任"，因此 **不建议**移除 `workspace_shell`；要修的是"AI 的权限不得超过发起者"，而不是"AI 不能执行命令"。

## 3. P1

### P1-1 AI run 快照与事件流无归属校验

**证据**

- `teamserver/src/ai/run.rs:1168`：`snapshot(&self, run_id, after)` 只按 run_id 查表
- `teamserver/src/ai/run.rs:1182`：`subscribe(&self, run_id)` 同样只按 run_id
- `teamserver/src/api/ai.rs:111` / `:126`：直接调用上述方法，未比较 `identity.key_id`
- `teamserver/src/mcp/surface.rs:389-393`：`resources/read` 的 `ai://runs/{id}` 直接 `snapshot(run_id, None)`
- `teamserver/src/mcp/mod.rs:164`：调用 `read_resource` 时**没有传 identity**
- 对照 `run.rs:1205` / `:1245`：`confirm`/`cancel` 都有 `state.operator != operator -> Forbidden`

**影响**：任意已认证操作员（含 Analyst）只要拿到 run_id，就能读到他人 AI 会话的完整指令、工具参数、命令 stdout/stderr（含凭据、文件内容），SSE 端点还能实时旁听。

**修复**：`snapshot`/`subscribe` 增加 `operator: &str` 参数并在内部比对；MCP `read_resource` 增加 identity 参数；`get_run`/`run_events` 传 `identity.key_id`。

### P1-2 AI 会话历史无归属校验

**证据**

- `teamserver/src/ai/chat_store.rs:67`：`load(session_id)`，表 `ts_ai_chat_sessions` 只有 `session_id` 主键
- `teamserver/src/ai/run.rs:1054`：`load_history(session_id)` 使用客户端传入的 `session_id`
- `teamserver/src/api/ai.rs:320`：`distill_session` 把该会话交给 LLM 并返回摘要

**影响**：知道/猜到 session_id 即可把他人的对话历史注入自己的上下文，再通过 `distill` 拿到摘要；多操作员部署下构成横向信息泄露。

**修复**：表增加 `operator` 列，`load/save` 都带 operator 条件；`session_id` 服务端生成（UUID）而非客户端自由指定。

### P1-3 master 无 CSP、本地文件接口任意路径、密钥明文

**证据**

- `master/src-tauri/tauri.conf.json:16-19`：`"csp": null`
- `master/src-tauri/src/local_fs.rs:173-174`（`local_read_base64`）、`:249-250`（`local_file_stat`）、`:270-278`（`local_read_chunk`）：直接 `PathBuf::from(path)`，无根目录白名单
- `master/src-tauri/src/local_fs.rs:204-216`（`local_write_base64`）：`resolve_dir(&dir)` 接受任意目录，仅清洗文件名
- `master/src/lib/apiClient.ts:90-146`：API key 明文存 localStorage
- `master/src-tauri/src/api.rs:80-90`：`persist_connection` 用 `std::fs::write` 明文写 `connection.json`
- `master/src-tauri/src/lib.rs:127-146`：上述命令全部注册给 WebView

**影响**：任何前端注入（第三方资源、未来引入的 Markdown/HTML 渲染、恶意插件页面）都能：读任意本地文件（SSH 私钥、浏览器凭据）→ 取 API key → 在用户目录写文件（含启动项），形成完整的本机失陷链。当前前端未使用 `dangerouslySetInnerHTML`，属于"有通道无触发点"，但缺少纵深防御。

**修复**：
1. 配置 CSP：`default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src ipc: http://ipc.localhost`
2. `local_fs` 增加"允许根目录"白名单（默认用户主目录/下载目录），`canonicalize` 后 `starts_with` 校验；拒绝符号链接逃逸
3. API key 改用系统凭据库（Windows Credential Manager / keyring），`connection.json` 只存非敏感字段；localStorage 不再存 key

## 4. P2

### P2-1 危险命令确认是子串黑名单，不是安全边界

- `teamserver/src/ai/confirm.rs:51-98`：`DANGEROUS_PATTERNS` 全部是小写子串匹配（`rm -rf`、`rm -r`、`shutdown`、`kill -9` 等）
- 可绕过：`rm -r -f`、`rm --recursive --force`、`find / -delete`、`python -c "import shutil; shutil.rmtree('/')"`、`$(printf '\x72\x6d') -rf /`、`$IFS`
- 定位：**UX 防误触**，不是安全控制。报告与界面文案都不应暗示"确认过就安全"
- 建议：保持现状但在文档/界面明确标注；如要做真边界，改用命令解析（shell AST）或容器/沙箱隔离

### P2-2 上传会话无总量配额

- `teamserver/src/websocket/upload_session.rs:224-256`：`total_size` 来自客户端 `upload_init`，无上限；临时文件在 `std::env::temp_dir()/smartlink-uploads/{uuid}.part`
- `teamserver/src/api/agents/upload_session.rs:39-50`：`size_bytes: u64` 直接透传
- 已有保护：`append_chunk` 校验 `received + len <= total_size`，且 offset 必须严格递增（`:283-296`），所以不能越写单文件；但没有"单文件最大值/总会话数/总磁盘占用"限制
- 影响：TaskAgent 角色可声明 1 TiB 并持续写，写满宿主机 `/tmp`
- 建议：`MAX_UPLOAD_BYTES`（如 2 GiB）、并发会话数上限、定期统计 temp 目录总量并拒绝超额

### P2-3 MCP 单请求 64 MiB

- `teamserver/src/mcp/mod.rs:52`：`MAX_MCP_BODY_BYTES = 64 * 1024 * 1024`
- `teamserver/src/mcp/mod.rs:64`：`DefaultBodyLimit::max(MAX_MCP_BODY_BYTES)`
- `file_transfer` 的 `content_base64` 解码后还会再复制一份（`ai/tools/transfer.rs:52-55`），单请求峰值可达 ~100 MiB
- 影响：少量并发即可打爆 teamserver 内存
- 修正上轮结论：MCP 的 `agent_exec`/`file_transfer` **会**经 `SessionApi` 走 REST（`ai/session.rs:30-70`），因此 RBAC 仍然生效，并非"对 Analyst 全开"；真实风险是 `run_task -> AI -> workspace_shell`（见 P0）
- 建议：按工具区分 body 上限（普通 RPC 1 MiB，文件传输 8 MiB），或改为分块上传复用 `upload_session`

### P2-4 `/ai/status` 与 `get_run` 不取身份

- `teamserver/src/api/ai.rs:224`：`get_status` 只有 `State`，无 `Extension<ApiIdentity>`
- `teamserver/src/ai/run.rs:1029-1047`：返回全部 provider 的 `id/label/kind/models/default_model/available` 和 `auto_distill`
- 影响：认证即可枚举 AI 供应商与模型清单（不含 key），为后续社工/定向攻击提供信息；同时说明该端点未纳入权限矩阵
- 建议：至少 `ReadApiAccess`，并考虑只返回 `available` 布尔值

### P2-5 lints 未继承到三个 crate

- 根 `Cargo.toml` 定义了 `unsafe_code = "forbid"`、`unwrap_used = "deny"`
- 仅 `client`、`client-cli`、`common`、`teamserver` 有 `[lints] workspace = true`
- 未继承：`master/src-tauri/Cargo.toml`、`agent/specter/Cargo.toml`、`agent/phantom/Cargo.toml`
- 影响：AGENTS.md 声称的 workspace 级约束对 UI 与两个 Rust agent 不生效
- 建议：三个 Cargo.toml 补 `[lints] workspace = true`，然后跑一次 clippy 修掉暴露项

## 5. P3

### P3-1 启动路径 `expect`

- `master/src-tauri/src/lib.rs:167`：`.run(...).expect("Tauri 运行时启动失败")`
- 影响：运行时初始化失败时 panic，用户只看到崩溃；可接受，但建议改为记录日志 + 弹窗后 `std::process::exit(1)`

### P3-2 完整命令明文进日志

- `teamserver/src/ai/tools/workspace.rs:90`、`:105-111`：`info!(%command, ...)` 原样记录整条 shell 命令
- 同类：`agent_exec` 的任务命令也会进审计/日志
- 影响：命令里若含口令、token、`curl -H "Authorization: ..."`，会落盘到 `logs/`（50 MB 滚动、保留 20 份）
- 建议：对含 `password|token|secret|key|Authorization` 的参数做掩码；或只记录命令前 200 字符 + hash

## 6. 通过项（已验证无问题）

| 项目 | 证据 |
|---|---|
| REST 统一鉴权 | `api/mod.rs:147` 对 protected router 整体 `route_layer(api_auth_middleware)`；`/auth/login`、`/`、Swagger 在外，符合预期 |
| 登录防爆破 | `api/login.rs` `LoginRateLimiter` + 失败固定 2s 延迟；成功/失败都写审计 |
| 常量时间比较 | `api/auth/mod.rs` 用 `subtle::ConstantTimeEq`；`auth/mod.rs:340 lookup_key_ct` 遍历全部条目 |
| 会话 token 过期 | `api/auth/mod.rs:235-250` 补 expiry；`auth/session.rs:23,26` 24h TTL + 30min idle |
| SQL 注入 | 全仓库仅 `database/backup.rs:45` 的 `VACUUM INTO` 拼接，已 `replace('\'',"''")`，路径来自 profile；其余全参数绑定 |
| 命令注入（载荷编译） | `payload_builder/compiler.rs:38-40` 用 `Command::args`，不拼 shell |
| 下载落盘 | `dispatch/filesystem/download.rs:500-504` 有 `sanitize_storage_name` + 冲突序号，不覆盖 |
| 上传分块顺序 | `upload_session.rs:283-296` offset 必须严格等于已收字节 |
| master HTTP 重试 | `send_with_connect_retry` 只在 `is_connect()` 重试，POST 不会重复副作用 |
| 前端 XSS 面 | 无 `dangerouslySetInnerHTML`、无 `as any`；分页纯函数有单测 |
| 插件 panic 隔离 | `plugins/mod.rs:631-660`、`plugins/commands.rs:76-118` 用 `catch_unwind` 包住 Python 回调，panic 不打断分发任务 |
| WebSocket 认证 | `/ws` 在 protected router 内，先经 `api_auth_middleware`，handler 再解析 credential（`session_ws.rs:35-58`） |

## 7. 设计取舍 / 已接受风险（不作为缺陷要求整改）

1. **AI 拥有宿主机全权 shell、无审批**：用户明确要求"完全信任、审批服务端化全部不要"。本报告只要求"AI 权限不超过发起者角色"，不要求移除能力。
2. **`workspace_shell` 的 cwd 不限 workspace**：同上，属产品设计；`workspace_read/write/edit` 限制在 workspace，shell 不受限是有意为之。
3. **危险命令确认弹窗**：定位为防误触 UX，不是安全边界（见 P2-1）。
4. **TLS 指纹 TOFU**：`master` 首次连接取指纹由用户确认，属可用性与安全的平衡；本次未发现降级校验。
5. **团队内部单操作员部署**：P1-1/P1-2 的横向读在单操作员场景影响有限，但 RBAC 既已实现，就应按角色闭环。
6. **`file_transfer` 落盘路径不设 workspace 围栏**：带 `local_path` 时按宿主机文件全权读写（`transfer.rs:137` 直接 `create_dir_all`，`:144` 写入）。按用户既定设计（AI 全权、不做服务端审批、不搞 workspace jail）不加路径围栏，边界改由 admin 角色门禁承担（`tools/mod.rs:326`）。

## 8. 质量门现状

整改后（2026-10-28）实测：

| 检查 | 结果 | 证据 |
|---|---|---|
| `cargo fmt -p red-cell -- --check` | exit 0 | 本次运行 |
| `cargo clippy -p red-cell --lib --all-targets` | exit 0（仅既有 warning，无 error） | `.artifacts/clippy-all-current.txt` |
| `cargo clippy -p master --lib --all-targets` | exit 0 | `.artifacts/clippy-master-current.txt` |
| `cargo test -p red-cell --lib` | 3039 passed / 0 failed | 本次运行（`--test-threads=1`），含 `rmpuo` 新增用例 |
| `cargo test -p red-cell --bin red-cell` | 68 passed / 0 failed | 本次运行（`--test-threads=1`） |
| 前端 `pnpm exec tsc --noEmit` | exit 0 | 本次运行 |
| 前端 `pnpm test` | 211 passed / 0 failed | 本次运行 |

说明：

- 原报告 `cargo clippy --all-targets` 的 10 处 `unwrap_used` 告警，已由 `dcac6f7` 在测试模块上放开该 lint 后清零。
- 追加 `-D warnings` 仍会失败：原因是 `common/` 里 7 处既有 `collapsible_if` / `manual_is_multiple_of` / `chunks_exact_to_as_chunks` 告警。这些不在本次审计条目内，未改动，避免夹带无关重构。

## 9. 未覆盖范围

1. `agent/demon/`（FROZEN）与 `agent/archon/` 的 C/ASM 解析器只做了抽样，未做逐函数缓冲区审计。
2. `agent/specter/` 的 Windows 内核/桌面 API 调用（`screen/`、`inject/`）只读未测。
3. UDP 媒体通道（ROADMAP 5.3/5.4）尚未实现，未审。
4. PyO3 `AssertUnwindSafe` 跨 FFI 的未定义行为风险：已确认有 `catch_unwind`，但 Python 对象在 panic 后的状态一致性未做动态验证。
5. 未做动态渗透测试；P0 的复现命令需要在有 LLM 配置的环境执行才能拿到完整证据链。

## 10. 建议修复顺序

1. **立即**：P0（`ai.rs` 补守卫 + 工具权限跟随角色）——这是唯一能让只读账号拿到 shell 的问题。
2. **本周**：P1-1、P1-2（run/会话归属），改动小、回归测试容易补。
3. **本周**：P1-3 的 CSP 与 `local_fs` 白名单（先做 CSP，再做白名单）。
4. **下周**：P2-2 上传配额、P2-3 MCP body 上限、P2-5 lints 继承。
5. **随手**：P2-1 文档标注、P2-4 补守卫、P3-1/P3-2。

## 11. 问题登记（beads）

| 等级 | issue | 标题 |
|---|---|---|
| P0 | `red-cell-c2-o8c0n` | AI 端点缺 RBAC，Analyst 可经 workspace_shell 在宿主机执行任意命令 |
| P1 | `red-cell-c2-sxmbz` | AI run 快照与事件流无归属校验 |
| P1 | `red-cell-c2-1pteo` | AI 会话历史无归属校验 |
| P1 | `red-cell-c2-90e8k` | master 无 CSP、local_fs 任意路径读写、API key 明文落盘 |
| P2 | `red-cell-c2-qdoh5` | 上传会话缺总量配额 |
| P2 | `red-cell-c2-d76k3` | MCP 单请求 64MiB 造成内存放大 |
| P2 | `red-cell-c2-sftrg` | lints 未继承到 master/specter/phantom |
| P2 | `red-cell-c2-yb27i` | cargo clippy --all-targets 因测试代码 unwrap_used 失败 |
| P2 | `red-cell-c2-0n5q5` | /ai/status 守卫、危险命令黑名单标注、命令日志掩码 |
| P3 | `red-cell-c2-jdues` | master 启动失败走 panic，未记录错误并以非零码退出 |

P0 与既有 `red-cell-c2-rmpuo`（工作区路径校验与审批凭证作用域接入执行路径）相关，已在 §12 一并整改。

## 12. 整改记录（2026-10-28）

| issue | 提交 | 内容 |
|---|---|---|
| `red-cell-c2-o8c0n` | `eee0924` | AI 端点补 RBAC，工具权限跟随发起者角色 |
| `red-cell-c2-sxmbz` | `eee0924` | AI run 快照与事件流按操作员归属校验 |
| `red-cell-c2-1pteo` | `2849d5c` | AI 会话历史按操作员隔离 |
| `red-cell-c2-90e8k` | `55b721a` | master CSP、本地文件白名单、API key 迁系统凭证库 |
| `red-cell-c2-qdoh5` | `25c8d39` | 上传会话大小/并发/临时空间配额 |
| `red-cell-c2-d76k3` | `e0ad824` | MCP 请求体按工具分级（普通 RPC 1 MiB，file_transfer 8 MiB） |
| `red-cell-c2-sftrg` | `dcac6f7` | specter/phantom/master 继承 workspace lints |
| `red-cell-c2-yb27i` | `dcac6f7` | 测试代码放开 `unwrap_used`，`clippy --all-targets` 转绿 |
| `red-cell-c2-0n5q5` | 本次整改提交 | 危险命令边界标注、命令日志掩码，子进程测试隔离 `RUST_LOG` |
| `red-cell-c2-jdues` | 本次整改提交 | master 启动失败改 `tracing::error` + `exit(1)`，不再 panic |
| `red-cell-c2-rmpuo` | 本次整改提交 | `file_transfer` 带 `local_path` 升格为 admin 能力；审批令牌作用域按现状核实 |
| `red-cell-c2-6zmz3` | 本次整改提交 | agent ID 统一归一化：纯数字按十进制、含 a-f 或 `0x` 前缀按十六进制 |
| `red-cell-c2-vuxd7` | `2896b70` | Specter/Archon 增加单例运行保护（命名互斥量 / 文件锁），同一主机不会重复驻留 |
| `red-cell-c2-vprz9` | `5ee0611` | Archon PPID 欺骗（命令 27）载荷注释纠正为小端，与实现一致 |
| `red-cell-c2-wtn5s.9` | `69b25ae` + 本次提交 | CLI 新增 `ai status/run/show/confirm/cancel`；master 审批弹窗补齐申请人、操作目标与脱敏后的参数全文 |

`red-cell-c2-rmpuo` 已按现状整改并关闭。它引用的 `ai-core` crate 已在 `9817a4c` 删除，`scope::CredentialScope`、`permission_rules` 均不存在。

审批凭证的作用域约束由 `confirm.rs` 的无状态 HMAC 批量令牌承担：`params_hash`（`confirm.rs:245`）是规范化 JSON 的 SHA-256；`batch_scope`（`confirm.rs:302`）按调用顺序把 `工具#参数哈希` 用 `;` 连接，重排、增删或改参即失效；签名域（`confirm.rs:318`/`:331`）为 `run_id | "batch" | scope | operator | exp`，60 秒 TTL，恒定时间比较。

「工作区路径校验」这一半落到工具分发层：`file_transfer` 一旦带 `local_path`，读写的就是 teamserver 宿主机文件，`requires_admin`（`tools/mod.rs:326`）按 `Permission::Admin` 拦截，AI 权限不超过发起者角色；只传 `content_base64` 或内联回传时只碰 agent 数据，仍按 agent 权限放行。新增用例 `file_transfer_with_local_path_requires_admin_role`（`teamserver/src/ai/mod.rs`）覆盖 Analyst/Operator 被拒、无 `local_path` 时不被该门禁拦截两种情况。

`red-cell-c2-6zmz3` 统一了 `agent` 参数的编码入口 `coerce_agent_id`（`teamserver/src/ai/tools/mod.rs`）：JSON 数字与纯数字字符串按十进制 u32 解析，含 `a-f` 或带 `0x` 前缀的字符串按十六进制解析，最终都格式化成 8 位大写十六进制。`agent_list` 返回的十进制 `AgentID` 现在可以原样回传；8 位纯数字若要按十六进制解释必须显式写 `0x`。`api.rs` 删除重复实现，改走同一函数。

---

审计人：Codex（自动审计）
证据基线：`d0cc5e3`；本文所有行号均对应该提交
