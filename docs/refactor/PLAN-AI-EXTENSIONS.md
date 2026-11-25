# SmartLink v2 · AI 扩展计划：技能读写 + MCP 客户端

> 2026-11-23 立。承接 `AI-REMOTE-DESIGN.md` §12.9–§12.11 与 `PLAN-REMOTE-SSH-RDP.md` §12。
> 本文件只改两件事：**① `skills/` 从只读改为读写；② 恢复「外部 MCP 客户端」**。其余既有决策不动（见 §11）。
> 自本文件起，`AI-REMOTE-DESIGN.md` 原 §12.10「技能只读 / MCP 全部不能」与 §12.11「技能为什么只读」「明确不提供 / MCP」三段作废。

## 0. 结论先行

| # | 结论 | 一句话理由 |
|---|---|---|
| 1 | **技能可读写** | 要在软件里直接养技能，不能只吃仓库里那五个内置手册 |
| 2 | **MCP 是客户端** | 我们连别人的 MCP server；自己**不**对外暴露 MCP 服务端 |
| 3 | **不加闸门** | 无确认弹窗、无接管锁、无只读开关；写操作只留 INFO 日志 |

三条新口径：

1. 技能四个工具 `skill_list / skill_read / skill_write / skill_delete`，**保存即热生效**。
2. MCP 配置进 `ts_settings`，外部工具名 `mcp__<server>__<tool>`，**单 server 崩溃不影响主循环**。
3. 工期 **+5 人天**（技能 2 + MCP 3），总盘子由 4–5 周变 **5–6 周**。

## 1. 先钉语义：MCP 客户端 ≠ MCP 服务端

| 方向 | 是什么 | 本项目 |
|---|---|---|
| **客户端** | 我们主动连别人的 MCP server，把它暴露的工具当作本地工具调用 | ✅ 本轮恢复 |
| **服务端** | 别人连进来，把 SmartLink 的能力当 MCP 工具用 | ❌ 仍然不做 |

v2 删掉的 `teamserver/src/mcp/`（`surface.rs` 等，886 行）是**服务端**；`ai/tools/mcp_client.rs`（920 行）才是**客户端**。
这次只把客户端拿回来，服务端继续不做。因此 `AGENTS.md` 删除项里的 `mcp/` 保持删除，只补一句「外部客户端已恢复」。

## 2. 技能读写

### 2.1 现状（已核对，行号为 1-based）

| 项 | 位置 | 值 |
|---|---|---|
| 技能文件名 | `core/src/ai/skill.rs:20` | `SKILL.md` |
| 根目录 / 环境变量 | `skill.rs:22` / `:24` | `skills` / `SMARTLINK_SKILLS_DIR` |
| 单文件上限 | `skill.rs:26` | 32 KiB（`MAX_SKILL_BYTES`） |
| 注入上限 | `skill.rs:28/:30` | 最多 2 个（`MAX_INJECTED_SKILLS`），每份正文 1,600 字符（`MAX_SKILL_CONTENT_CHARS`） |
| 数量 / 名字长度 | `skill.rs:32` / `:34-36` | 64 个（`MAX_SKILLS`）/ 2–64 字符 |
| 加载入口 | `skill.rs:172` / `:187` | `load_default()` / `load(root)`，启动扫一次 |
| 查询与渲染 | `skill.rs:258` / `:285` / `:313` | `listing()` / `search()` / `render_for_prompt()` 已齐全 |
| 单文件解析 | `skill.rs:376` | `load_skill_file()`：强制 `name / description / version / applies_to / tools / risk`，`max_context_tokens` 可选；必须 `---` front matter |
| 名字校验 | `skill.rs:509` | `validate_name()`：只允许小写字母、数字、连字符，2–64 字符，首尾不能是 `-` |
| 注册表字段 | `core/src/ai/run.rs:1344` | `skill_registry: SkillRegistry` —— **普通字段，无内部可变性** |
| 对外查询 | `run.rs:1939` | `skills_listing()` 已有完整实现，目前没有 Tauri command / HTTP 路由调用它 |
| 工具常量 | `core/src/ai/tools/mod.rs:35-61` | 固定 14 个工具；`definitions()` 在 `:97` |

内置五个技能：`smartlink-command-exec`、`smartlink-file-ops`、`smartlink-incident`、`smartlink-screen`、`smartlink-triage`。
`SKILL.md` 长这样（`skills/smartlink-triage/SKILL.md:1-9`）：

```markdown
---
name: smartlink-triage
description: 会话排障与状态巡检：先看全局状态，再决定是否动手，避免盲目执行命令
version: 1.0.0
applies_to: [all]
tools: [smartlink_api, agent_exec, result_read, listener_control]
risk: read
max_context_tokens: 700
---
```

### 2.2 必须改的一处：注册表要能热重载

`run.rs:1344` 目前是 `skill_registry: SkillRegistry`，运行期只读。
`run.rs:2133` 把它 `clone()` 进 run 循环，`run.rs:2804` 用它检索并渲染。
**只写文件不重扫，提示词不会变**，会出现「界面显示已保存、实际没生效」的假象。

改法：

```rust
// 结构体字段
skill_registry: std::sync::Arc<tokio::sync::RwLock<SkillRegistry>>,

// run 循环里（不能跨 await 持锁）
let (picked, rendered) = {
    let guard = self.skill_registry.read().await;
    let picked = guard.search(&instruction, skill_platform, MAX_INJECTED_SKILLS);
    (picked.len(), guard.render_for_prompt(&picked))
};
```

`Arc` 让所有 run 共享同一份；`tokio::sync::RwLock` 与 `run.rs:20` 现有导入一致；
读锁只在同步块里取、出块即释放，不跨 `await`。
写路径重新 `SkillRegistry::load(root)` 后 `*guard.write().await = new_registry`。

### 2.3 写路径（顺序固定，任一步失败即中止）

1. `validate_name(name)`（复用 `skill.rs:509`），并强制 front matter 里的 `name` 等于目录名。
2. 正文总字节 ≤ `MAX_SKILL_BYTES`（32 KiB）。
3. 写到 `skills/<name>/.SKILL.md.tmp`。
4. 直接用 `load_skill_file(tmp)` 解析：front matter 缺字段、`risk` 拼错、`applies_to` 为空、非 UTF-8 一律拒，返回中文原因。
5. 若 `SKILL.md` 已存在：先复制到 `skills/.history/<name>/<unix_ms>.md`。
6. 删旧文件 → `rename(tmp, SKILL.md)`（Windows 上 `rename` 不能覆盖已存在目标，所以先删；已有备份兜底）。
7. `SkillRegistry::load(root)` 重扫，替换 `RwLock` 内容。
8. 返回 `{ ok, name, bytes, sha256_before, sha256_after }`。

补充规则：
- **新建**时若已有 64 个技能 → 拒绝，提示先删。
- **删除**只删 `SKILL.md`，目录里还有别的文件就保留目录并 WARN；目录空了再 `remove_dir`。
- **改名**不单独开工具：模型用 `skill_write` 写新名 + `skill_delete` 删旧名；UI 的「重命名」按钮走同一个后端函数。
- `.history` 每个技能保留最近 20 版，FIFO 覆盖。
- `load()` 只认含 `SKILL.md` 的子目录（`skill.rs:214-218`），所以 `.history` 不会被当成技能加载。

### 2.4 四个工具的签名

| 工具 | 入参 | 返回 |
|---|---|---|
| `skill_list` | `{}` | `{ skills: [{ name, description, version, applies_to, tools, risk, sha256, path }], invalid: [{ path, reason }], root }` |
| `skill_read` | `{ name }` | `{ name, content, bytes, sha256 }`（`content` 为完整 `SKILL.md`，含 front matter） |
| `skill_write` | `{ name, content }` | `{ ok, name, bytes, sha256_before, sha256_after }` |
| `skill_delete` | `{ name }` | `{ ok, name, removed_bytes, backup }` |

失败统一返回错误码 + 中文原因，沿用现有 `ToolError` 风格：`SKILL_NAME_INVALID / SKILL_TOO_LARGE / SKILL_PARSE_FAILED / SKILL_LIMIT_REACHED / SKILL_NOT_FOUND`。
**不做的**：不支持改 `SKILLS_DIR_ENV` 指向的目录之外；不支持子目录嵌套；不支持二进制附件。

### 2.5 UI：`SkillsTab`

`master/src/pages/settings/SkillsTab.tsx`：

- 左列表：`name` + `version` + `risk` + `sha256` 前 8 位；非法条目单独一块，显示路径与中文原因。
- 右编辑器：`textarea` 编辑 Markdown + 「预览」页签（只渲染正文，不执行 HTML）。
- 顶部按钮：新建 / 删除 / 重命名 / 打开技能目录 / 保存。
- 保存失败在编辑器下方行内报错，不用 Toast 顶掉输入内容。
- 页头一行状态：「保存即生效；旧版留在 `.history`，最多 20 版」。
- 数据只走 Tauri command：`ai_skills_list / ai_skills_read / ai_skills_write / ai_skills_delete`，落 `master/src-tauri/src/commands/skills.rs`，在 `master/src-tauri/src/lib.rs:300` 的 `generate_handler!` 注册。

## 3. MCP 客户端

### 3.1 历史实现直接取回

被 `318e085`（P2 精简）删掉，改动在 `33df3d9`：

```powershell
git show 33df3d9:teamserver/src/ai/tools/mcp_client.rs > $env:TEMP\mcp_client.rs
```

920 行（`git show 33df3d9:teamserver/src/ai/tools/mcp_client.rs | Measure-Object -Line`），已完成 stdio / HTTP 两种传输、命名空间、风险分级、失败隔离、审计。
移植目标：`core/src/ai/mcp/`，拆四个文件：

| 文件 | 职责 |
|---|---|
| `mod.rs` | `McpHub`：server 配置表、会话池、`definitions()` 与 `call()` 入口 |
| `config.rs` | `McpServerConfig` 序列化 / 反序列化、校验、密钥读取 |
| `transport.rs` | `stdio` 子进程与 `http` 两种传输，行分隔 JSON-RPC |
| `client.rs` | `initialize → tools/list → tools/call` 握手与超时控制 |

删掉的部分：旧版读 `.yaotl` profile 的逻辑（v2 profile 已废）、旧 `Risk` 三级（见 §3.2）。

### 3.2 配置模型：进 `ts_settings`，不进 profile

照 `core/src/database/settings.rs:17` 的 `ai.providers_json` 写法：

| 键 | 值 |
|---|---|
| `ai.mcp_servers_json` | server 数组的 JSON |
| `ai.mcp.secret.<server>.<key>` | 单个环境变量 / 请求头的值（与 API 密钥一样明文入库，界面必须写明） |

单个 server 的字段：

```json
{
  "name": "filesystem",
  "kind": "stdio",
  "command": "npx",
  "args": ["-y", "@modelcontextprotocol/server-filesystem", "D:\\work"],
  "env_keys": ["HOME"],
  "url": "",
  "header_keys": [],
  "enabled": true,
  "timeout_sec": 30
}
```

- `name`：只允许 `[a-z0-9-]{1,32}`，入库前统一转小写；重名拒绝。
- `kind`：`stdio` 或 `http`，二选一；`stdio` 必填 `command`，`http` 必填 `url`。
- `enabled`：**替代旧的 `Risk(confirm|danger|disabled)`**。没有确认环节，只有开关；关掉即不注册工具。
- `timeout_sec`：默认 30，上限 120。

### 3.3 传输与协议

| 项 | 值 |
|---|---|
| 协议版本 | `2025-06-18` |
| `stdio` | 拉起子进程，stdin/stdout 行分隔 JSON-RPC；stderr 保留尾部 8 行用于报错 |
| `http` | Streamable HTTP，`POST` 单端点，会话头 `Mcp-Session-Id` |
| 握手 | `initialize` → 读 `serverInfo` / `capabilities` → `tools/list` |
| 调用 | `tools/call`，`arguments` 原样透传模型的 JSON |
| 超时 | 单次调用默认 30 s，UI 可调，硬上限 120 s |
| 并发 | 同一 server 串行（stdio 管道不能交错），不同 server 并行 |
| 响应上限 | 256 行 / 2 MiB；超出截断并在结果里标明 |
| 工具数上限 | 单 server 200 个 |

### 3.4 工具命名与注册

- 外部工具名：`mcp__<server>__<tool>`。OpenAI 函数名只允许 `[A-Za-z0-9_-]`，旧版的点号（`mcp.<server>.<tool>`）有兼容风险，不再使用。
- `<server>` 已是 `[a-z0-9-]`；`<tool>` 里的其它字符统一替换成 `_`。
- 与内置 14 个工具重名时**内置优先**，外部那条跳过并打 WARN（不静默）。
- 注册点：`core/src/ai/tools/mod.rs:97` 的 `definitions()` 先出内置 14 个，再追加 `hub.definitions()`。
- 分发点：工具名以 `mcp__` 开头就转 `hub.call()`，其余走原有分支。
- `McpHub` 挂在 `ToolContext`（`tools/mod.rs:537`）上，用 `Arc` 共享；`ToolContext` 现有字段都是借用，新字段用 `Option<Arc<McpHub>>`。

### 3.5 失败隔离与错误码

| 错误码 | 场景 |
|---|---|
| `MCP_SERVER_UNAVAILABLE` | 子进程起不来 / HTTP 连不上 |
| `MCP_SERVER_DISABLED` | `enabled=false` |
| `MCP_TOOL_NOT_FOUND` | `tools/list` 里没有这个名字（可能刚变） |
| `MCP_TIMEOUT` | 超过 `timeout_sec` |
| `MCP_ERROR` | 协议层错误（JSON-RPC error） |
| `MCP_TOOL_ERROR` | 工具本身返回 `isError=true` |

一个 server 崩溃只影响自己的工具：标记该 server 不可用、下次调用前重连；主对话和其它 server 照常。

### 3.6 对话内管理工具（AI 可以直接改配置）

| 工具 | 入参 | 作用 |
|---|---|---|
| `mcp_list_servers` | `{}` | 名称 / 传输 / 状态 / 工具数 / 最近错误 |
| `mcp_add_server` | 同 §3.2 字段 | 写 `ts_settings`，立即握手，失败回滚配置 |
| `mcp_remove_server` | `{ name }` | 停会话、删配置、删对应 `ai.mcp.secret.*` |
| `mcp_refresh` | `{ name? }` | 省略 name 刷新全部；重拉 `tools/list` |

**无确认弹窗**（与 §11 的「删闸门 B」一致）。每次增删改打 INFO：`server / kind / enabled / tool_count / 来源(ui|ai)`。

### 3.7 UI：系统设置第五个页签「MCP 服务」

- 服务列表：名称、传输（stdio/http）、状态（已连接/不可用/已停用）、工具数。
- 新增表单：先选 stdio 或 http，再按 §3.2 字段填；密钥类字段单独一行，只显末四位。
- 每行操作：启用开关、刷新工具、删除、展开看工具名。
- 页头提示：「配置明文存本地 SQLite；拿到 `.sqlite` 即可读走」。
- 空态文案：「还没有 MCP 服务。添加后它的工具会直接出现在对话里，名字前缀 `mcp__`」。

### 3.8 安全边界（写死，不再讨论）

- 只拉起用户在界面或对话里**明确写下的命令**，不做目录扫描、不做自动发现。
- 不回显环境变量值；日志只记参数名不记参数值（沿用 `33df3d9` 的 `ai.mcp.call` 做法）。
- 外部工具结果同样走 100 KiB / 4,000 tokens 截断。
- 进程退出时统一 kill 所有 stdio 子进程，避免孤儿。

## 4. 对话内管理矩阵

| 对象 | 聊天里能做 | 不能做 | 为什么 |
|---|---|---|---|
| 长期记忆 | 记一条、忘一条、查 | 批量清空 | 清空属于「重置」，放面板按钮 |
| 技能 | 列出、读全文、写（新建/覆盖）、删 | 改 `skills/` 之外的路径；写超过 32 KiB | 路径由 `validate_name` 锁死在一层目录；上限沿用 |
| MCP | 增删 server、刷新工具、直接调用外部工具 | 暴露我们自己的 MCP 服务端 | 只做客户端；服务端仍删 |
| 插件 | — | 不支持 | `plugins/`（PyO3）已删，不引 Python 运行时 |

## 5. 数据与迁移

| 项 | 变化 |
|---|---|
| 数据库表 | **无新增表** |
| `ts_settings` | 新增 `ai.mcp_servers_json`、`ai.mcp.secret.<server>.<key>` |
| 文件系统 | 新增 `skills/.history/<name>/<unix_ms>.md`，每技能最多 20 版 |
| 内存 | `SkillRegistry` 改为 `Arc<RwLock<_>>`；新增 `McpHub` |
| 兼容 | 五个内置技能不动；`skills/` 根目录解析规则不变 |

## 6. 日志

统一 `tracing`，全部 INFO 起（部署默认级别能复盘）：

| 事件 | 字段 |
|---|---|
| 技能写入 | `name / bytes / sha256_before / sha256_after / source(ui|ai)` |
| 技能删除 | `name / bytes / backup_path / source` |
| 技能重载 | `root / loaded / invalid / elapsed_ms` |
| MCP 配置变更 | `server / kind / enabled / action(add|remove|update) / source` |
| MCP 握手 | `server / protocol_version / tool_count / elapsed_ms` |
| MCP 调用 | `server / tool / arg_keys / elapsed_ms / ok / error_code`（**不记参数值**） |
| MCP 失败 | `server / error_code / stderr_tail(8 行)` |

## 7. 里程碑与工时

在 `AI-REMOTE-DESIGN.md` §9 的 M 序列上插入 M3.5，并调整 M1.6：

| 阶段 | 内容 | 工时 | 交付判定 |
|---|---|---|---|
| M1.6（调整） | 五页签（模型服务 / 技能工具 / MCP 服务 / 界面设置 / 关于诊断）；`SkillsTab` 带编辑器 | 3 人天（原 2.5） | 五个页签可用；技能可增删改并保存即生效；MCP 页可增删启停 |
| M3（扩） | 感知阶梯 + `redact.rs` + 记忆合并 + `memory_forget` + `skill_list/read/write/delete` + `SkillStore` + 热重载 | +5 人天（原 3） | 写坏文件被拒并回中文原因；保存后下一轮提示词立即变 |
| M3.5（新） | MCP 客户端：`core/src/ai/mcp/` + 四个管理工具 + 注册/分发 | 3 人天 | 加一个 stdio server 后工具出现在 `definitions()`；杀掉子进程只影响自身 |

新增合计 **+5 人天**（技能 2 + MCP 3）；含原 M1.6 增量 0.5，UI 侧共 +3 人天。
`PLAN-REMOTE-SSH-RDP.md` §12 的 **4–5 周**相应改为 **5–6 周**。

## 8. 验收清单

技能：

- [ ] 新建 `foo` → `skills/foo/SKILL.md` 出现，`skill_list` 立即可见。
- [ ] 覆盖 `smartlink-triage` → 下一轮对话注入的是新正文（不是旧缓存）。
- [ ] 写一个缺 `risk` 的文件 → 返回 `SKILL_PARSE_FAILED` 和中文原因，磁盘不留半成品。
- [ ] 写 `../../etc/passwd`、`Foo`、`a`、65 字符名 → 全部拒绝。
- [ ] 写 33 KiB → 拒绝；写 32 KiB 整 → 通过。
- [ ] 删除后 `.history/<name>/` 里有备份；目录非空时目录保留。
- [ ] 第 21 次覆盖后最旧备份被清掉。

MCP：

- [ ] 加一个 stdio server（如 filesystem）→ 握手成功，工具以 `mcp__filesystem__*` 出现。
- [ ] 加一个 `http` server → 会话头正确，`tools/list` 能取回。
- [ ] `enabled=false` → 工具消失，`mcp__` 调用回 `MCP_SERVER_DISABLED`。
- [ ] 杀掉子进程 → 该 server 的工具报 `MCP_SERVER_UNAVAILABLE`，内置工具与其它 server 正常。
- [ ] 外部工具名与内置撞名 → 内置生效，日志有 WARN。
- [ ] 重启程序 → 配置仍在（`ts_settings`），自动重连。
- [ ] 退出程序 → 没有残留子进程。

## 9. 风险与已知坑

| 风险 | 处理 |
|---|---|
| `RwLock` 跨 `await` 持锁导致死锁 | 只在同步块内取读锁，先渲染成 `String` 再 `await` |
| Windows `rename` 不能覆盖 | 先备份、再删旧、再 rename；失败时从 `.history` 恢复 |
| 与 `AGENTS.md`「`mcp/` 已删」冲突 | 已改为「服务端已删；外部客户端按需启用」，见 §10 |
| 工具名含点号 | 统一 `mcp__<server>__<tool>`，非 `[A-Za-z0-9_-]` 字符替换为 `_` |
| 技能写入把内置技能改坏 | 写前解析校验 + `.history` 20 版；没有额外闸门 |
| stdio 子进程泄漏 | `McpHub` 实现 `Drop` + 退出钩子统一 kill |
| 配置里的密钥明文 | 与现有 API 密钥同一策略，UI 明确提示，不假装加密 |

## 10. 与既有文档的引用关系

| 文档 | 原内容 | 现在 |
|---|---|---|
| `AI-REMOTE-DESIGN.md:284/286/413/433/445/473-483/485/500-525` | 四页签、技能只读、MCP 不提供 | 本文件生效后按 §2/§3 改写（已同批修订） |
| `AGENTS.md:45` | 已删项含 `mcp/` | 补「`mcp/` 为服务端；外部 MCP 客户端已恢复」 |
| `ARCH-V2-RUSTDESK.md:230` | MCP 客户端 **删** | 补一行：客户端恢复，服务端仍删 |
| `PLAN-V2-COMPLETE.md:108`（D15）/ `:160`（D67） | 砍 `mcp_client.rs` / MCP 整组 | 历史记录不改写，以本文件为准 |
| `PLAN-REMOTE-SSH-RDP.md:511-525` | 合计 4–5 周 | 加 +5 人天 → 5–6 周 |

## 11. 既有决策快照（不可翻案）

| 项 | 定稿 |
|---|---|
| AI 形态 | 右侧可停靠面板（360–720 px，收起 48 px，`Ctrl+J`）；全屏复用同一组件 |
| AI 命名 | 不带 `AI` 前缀：智能助手 / 模型设置 / 运行日志 / 长期记忆（脚本不设界面） |
| 记忆 | 两套合一：`ts_ai_knowledge` → `ts_ai_memory`，M3 迁移；“知识库”不再单独成页 |
| 闸门 | 删闸门走 B：连 UI 角标一起删；无确认弹窗 / 接管锁 / 租约 |
| 侧栏 | 六项四字：会话总览 / 监听管理 / 载荷生成 / 抓取结果 / 运行日志 / 系统设置；SSH / RDP 并入会话总览页签 |
| 系统设置 | 五个页签：模型服务 / 技能工具 / MCP 服务 / 界面设置 / 关于诊断 |
| 不抄 | DeskVNC 的 lease 与 Capability；purple 的 `--read-only` / vault / append-only JSONL / OCR；fileterm 的三层策略与一次性审批队列 |