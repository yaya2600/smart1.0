# FILETERM-ANALYSIS · St0ff3l/fileterm 对照与 SmartLink 远程模块增补（v0.1）

> 状态：纯分析稿，不改代码，不改 `PLAN-REMOTE-SSH-RDP.md` 正文。
> 本文只回答一个问题：fileterm 已经踩过的坑，哪些应该并进我们的 M0 / M2 / M3 / M5。
> 增补点按章节号列出，M0 开工时一并追加到 `docs/refactor/PLAN-V2-COMPLETE.md` 的开工点。

## 0. 结论先行

1. **RDP 引擎没有可抄的东西**。fileterm 的调研结论与我们的 `PLAN-REMOTE-SSH-RDP.md` §1 / §4 完全一致（IronRDP 优先、FreeRDP 只作对照、不同时维护两套），他们也只是停在提案，没有落地代码。照 docs.rs 写，别照他们的文档写。
2. **真正值钱的是四个工程件**：会话 worker 监督层、取消代数、传输断点恢复、终端输入配额。这四件都是「不写就一定会出事故、出了事故很难查」的类型，而且每件不超过 150 行。
3. **他们的权限模型整体不抄**。fileterm 有 MCP/CLI 三层策略 + 一次性审批队列 + 调用审计表，那是给「外部 Agent 不可信」设计的；我们的前提是「AI 就是操作者」，抄进来等于把确认弹窗重新装回去。

## 1. 对象事实（已核实）

| 项 | 值 |
|---|---|
| 仓库 | `St0ff3l/fileterm`（用户写的 `st0ff3fl` 是笔误；GitHub API 对错拼 404） |
| 许可 | MIT（README badge + `LICENSE`） |
| 技术栈 | Tauri 2 + Rust + React/TS；`russh 0.63.1`、`russh-sftp 2.3`、`suppaftp 10.0.2`、`portable-pty`、`tokio-serial`、`aes-gcm`、`argon2`、`zeroize` |
| 产品面 | SSH / SFTP / FTP-FTPS / Telnet / Serial 的桌面工作台，标签页 + 传输任务 + 内置 AI Copilot + 外部 MCP/CLI 桥 |
| 规模 | 约 2224 个文件；`sessions/ssh/tests/mod.rs` 3132 行、`services/mcp/tests` 1427 行 |
| 成熟度 | 443 stars / 61 forks，`2.3.4-beta.12`，最后 push 2026-11-22（活跃） |
| 本地副本 | `$env:TEMP\fileterm-src\fileterm-main`（zip 解压，只读对照用） |

**结构性差异**：fileterm 是「多协议客户端」，我们是「单机单用户 C2 + 远程操作台」。他们的多协议抽象、权限桥、升级器都是为分发产品服务的，与我们的单二进制模型无关，抄之前先过一遍 §4。

## 2. 值得抄的五个硬设计

### 2.1 会话 worker 必须有监督层（最高优先）

现象：fileterm 早期把 `run_worker_loop` 直接 `spawn` 掉，循环内 panic 会静默杀死任务——`JoinHandle` 无人 await，没有日志、没有状态更新，renderer 永远显示「已连接」。

现在的写法（`apps/tauri/src-tauri/src/sessions/ssh/runtime.rs:18-22`，注释原文）：

```
监督层：run_worker_loop 过去直接 await 在这个 spawn 里，循环内任何
panic 都会被 tokio 捕获后静默杀死任务——JoinHandle 无人 await，没有
日志、没有状态更新，renderer 永远显示「已连接」。
```

做法：把 worker 再包一层 task，`await` 它的 `JoinHandle`，`JoinError` 分类（`is_cancelled` / `is_panic`）后写 per-session 日志 + 广播状态 + 判定是否重连（`runtime.rs:34-95`）。关闭链路只用 `CancellationToken`，注释明确「不用 abort，所以 JoinError 一定是 panic」。

**落到 SmartLink**：

- `core/src/remote/ssh/session.rs`、`core/src/remote/rdp/pump.rs` 每个会话都留一个 `supervisor`：内层 worker 只管协议循环，外层负责 `JoinHandle`。
- 契约写死：**worker 退出（含 panic）⇒ 会话状态必须离开 `Ready`**。这是唯一能让「UI 显示已连接但实际假死」不可能发生的机制。
- panic 分类只做三件事：`error!` 一条（含 session_id、阶段、`is_panic`）、状态置 `Failed`、发 `DomainEvent::RemoteSessionState`。不做自动重连决策（重连是用户或 AI 的显式动作）。

### 2.2 取消用「代数 + 等落地」，禁用 abort

`apps/tauri/src-tauri/src/services/transfers/run_lifecycle.rs` 的三个函数值得原样搬语义：

| 位置 | 语义 |
|---|---|
| `:1` `remove_transfer_run_if_generation` | 只有 handle 的 generation 与当前一致才删；旧任务不能覆盖新任务 |
| `:22-34` `cancel_and_wait_transfer_run` | 先 `cancel()`，再 `timeout(TRANSFER_STOP_TIMEOUT, handle.wait_until_settled())`，最后按代清理 |
| `:39-61` `cancel_and_wait_all_transfer_runs` | 关闭时逐个等落地，不是一把 abort |

理由：`abort()` 打断在 `.await` 点上，Drop 里可能还有未刷盘的写、未归还的借出缓冲区；等落地保证「取消返回 = 资源已释放」。旧任务存活且继续写，会把新会话的输出串到旧会话里。

**落到 SmartLink**：`remote_close`、重连、`resize`、切换 RDP 分辨率，全部走「`generation += 1` → cancel token → `wait_until_settled()` → 按代删」；`JoinHandle::abort()` 在 `core/src/remote/` 里禁止出现（评审红线，可加 clippy 自定义 lint 或直接 grep 门禁）。

### 2.3 协议能力分开，不造万能 `RemoteSession`

`docs/decisions/0002-protocol-boundaries.md:13-17`：SSH/SFTP 与 FTP 在 controller/protocol 层分离，「UI 可以共享文件面板体验，但不把协议能力揉成一个含大量空能力的 `RemoteSession`」。

注意他们分的是**能力**，不是**配置**。fileterm 的连接配置仍然是一张表。我们 `PLAN-REMOTE-SSH-RDP.md` §5 的 `targets.rs`（ssh/rdp 统一模型）与之不冲突：**配置统一、能力分开**。

**落到 SmartLink**：

- `remote_targets.kind` 只决定必填字段与默认端口，不决定 trait。
- 不写 `trait RemoteSession { exec(); input(); screenshot(); }`。SSH 有 `exec/shell/sftp`，RDP 有 `frame/input/clipboard`，交集只有 `close/status`，就只共享 `close/status`。
- 与 §6.8 的「唯一输入编码器」配套：编码器是 RDP 内部的，不是跨协议的。

### 2.4 可恢复传输：当前方案的真缺口

现状：`PLAN-REMOTE-SSH-RDP.md` §5 只写了 `sftp.rs` 的 `ls / get / put / rm / rename`，§13「明确不做」也没提断点。M3 的验收是「SFTP 能传文件」——一个 8 GB 文件在第 7 GB 断线，就是从头再来。

fileterm 的成文规则（`docs/decisions/0003-resumable-transfer-staging.md:9-13`）：

1. 写入目标同目录的 `.part`，完成大小校验后再 `rename` 到正式名。
2. root 模式用 `/var/tmp` 独占 staging（避开 tmpfs 的 `/tmp`），校验后由 sudo 搬到目标目录。
3. 替换前检查符号链接与 uid；符号链接 / 异属主目标走原 inode 写回，不 rename。
4. FTP 优先 `APPE`，否则 `REST + STOR`；校验不过就删掉不可信断点，从零重传。
5. **不做无序并行写**——除非将来有持久化范围位图并能证明连续区间。

数据模型在 `services/transfers/model.rs:84-106`：`TransferManifest{version,directories,files}`、`TransferManifestEntry{partial_path,staging_path,source_identity,transferred_bytes}`、冲突策略 `skip / replace`。

**落到 SmartLink（建议作为 M3.5，不塞进 M3）**：

- 只抄第 1、3、5 条。第 2 条不抄：单用户桌面版，用户自己有 sudo，需要 root 写就走 `remote_ssh_exec`，不在我们进程里做 staging 提权。
- 落点：`core/src/remote/ssh/sftp.rs` 旁边加 `transfer.rs`，`partial_path = format!("{dest}.smartlink-part")`，状态机 `Running → Verifying → Committed`，失败保留断点，只有大小校验失败才删。
- 最小可用形态：`put` 支持 offset 续传 + 结束校验；`get` 同理。不做目录清单持久化，不做冲突策略枚举（默认 replace，UI 一问即可）。

### 2.5 终端输入配额：满额整次拒绝，不截断

`sessions/terminal_input.rs:5-12`：

```
const MAX_INPUT_BYTES: usize = 1024 * 1024;        // 单次上限 1 MiB
const TOTAL_INPUT_BYTES: usize = 16 * MAX_INPUT_BYTES;  // 全局 16 MiB
static INPUT_BUDGET: Semaphore(16 MiB);
static CONTROL_BUDGET: Semaphore(4096);            // 控制字节旁路
```

关键细节（`:29-43`）：超过 1 MiB 直接返回 `Terminal input backlog full; input was not sent`，**整次拒绝**，不截断；每条至少记 64 字节，防止空输入刷爆队列元数据；控制字节（`< 0x20` 的小包）有独立 4 KiB 额度，粘贴洪水把主额度打满后 `Ctrl+C` 仍能进去。

**落到 SmartLink**：

- `remote_ssh_write` 与 `remote_rdp_input` 共用一份 `REMOTE_INPUT_BUDGET_BYTES`（建议同样 16 MiB），单次 1 MiB，控制字节旁路 4 KiB。
- 超限返回结构化错误 `RemoteInputBusy`，前端 toast 走 warn 色；不排队、不截断、不丢半条。
- **RDP 单独处理**：`mouse_move` 高频且可合并，不进字节额度，进每会话 `InputQueue` 的「同类型覆盖」槽；键盘与按键事件才计费。否则一次画布拖动就把额度打满。
- 与 §6.8 规则 3 一致：配额不构成人工/AI 的优先级，只是背压。

## 3. 对 `PLAN-REMOTE-SSH-RDP.md` 的逐条增补

| 章节 | 增补内容 | 归属 |
|---|---|---|
| §2 边界与硬约束 | 加一条：**worker 退出（含 panic）即视为断线，UI 不得继续显示 `Ready`**；`remote/` 内禁用 `abort()` | M0 写进红线 |
| §5 模块骨架 | 每协议加 `supervisor.rs`（`ssh/supervisor.rs`、`rdp/supervisor.rs`）；M3.5 时加 `ssh/transfer.rs` | M0 建空文件 |
| §6.1 会话注册表 | 每会话记录 `generation: u64` 与 `JoinHandle`；`Ready` 只由 supervisor 置位 | M2 |
| §6.4 SSH 状态机 | `Closed` 拆成 `Closed(user)` / `Failed(reason)`；`Failed` 才允许 UI 提供重连按钮 | M2 |
| §6.5 终端输出通道 | 补输入侧配额常量与错误码（见 2.5） | M3 |
| §6.8 键鼠输入通道 | 补「`mouse_move` 合并、不占字节额度；键盘/按键计费」 | M5 |
| §10 M2 验收 | 加：kill -9 掉模拟 server 后 3 秒内状态变 `Failed`，日志有且仅有一条 `action=remote_worker_exit` | M2 |
| §10 M3 验收 | 加：8 GB 传输中断后重启进程可续传，已传字节不重算 | M3.5 |
| §11 风险清单 | 加两条：「假连接」（UI Ready 但 worker 已死）、「旧任务复活」（旧 generation 回写覆盖新会话） | M0 |
| §13 明确不做 | 加：不做并行 offset 分片上传（无范围位图，失败不可判可信） | 文档 |
| §14 待办 | 加：M0 写 `docs/decisions/0001-remote-session-supervision.md` 与 `0002-remote-protocol-capabilities.md`，正文各 ≤60 行 | M0 |

## 4. 明确不抄（含理由）

| fileterm 的东西 | 为什么不抄 |
|---|---|
| MCP/CLI bridge + 三层策略（只读 / 基础安全 / 完全访问）+ `action_review` 一次性审批队列 | 前提相反。他们防的是「外部 Agent 乱来」；我们的模型是「AI 就是操作者」。抄进来 = 把确认弹窗装回去，与 §0.1 定稿冲突。**只抄一句原则**：策略判定在 Rust 侧，不靠前端隐藏。 |
| `mcp-calls.jsonl` 调用审计（8 MiB × 2 轮转） | 我们的审计 = 现有 `tracing` 日志（§7.1）。多一份 JSONL 等于第二个日志系统，违背「尽可能简单」。 |
| 系统钥匙串 / argon2 / 字段级 AAD 绑定 + 明文迁移 | 我们用 `DbMasterKey` + HKDF + AES-256-GCM（§6.7）。argon2 需要主口令，等于给单机单用户加启动门槛。 |
| 自更新器、S3/WebDAV 备份、安装包矩阵 | 与远程模块无关，且我们是单 exe 分发。 |
| FTP / FTPS / Telnet / Serial / SSH 隧道 / 端口转发 | 不做。主场景是 SSH + RDP。隧道若将来要，单独开方案。 |
| VNC（`docs/plans/active/rdp-vnc-support.md:10-13`） | 我们已定不做（§13）。他们建议「先 VNC 再 RDP」是因为 VNC 协议简单、可先验证画面通道；我们不铺第二套协议。 |
| 前端 Zustand 不引入、双运行时拆分（`docs/decisions/0004/0005`） | 我们是 Tauri 单进程单壳，没有他们的双运行时问题。 |
| 「>1000 行必须拆、目标 ≤800」 | 我们已有更严的「单会话 ≤300 行新增、一个会话搬一个模块」。抄他们的数字反而放宽了。 |

## 5. 执行顺序建议

**立刻做（并入 M0，约 80 行文档 + 两个空壳文件）**

1. `docs/decisions/0001-remote-session-supervision.md`：写死「worker 退出即断线」「禁用 abort」「generation 语义」。
2. `docs/decisions/0002-remote-protocol-capabilities.md`：配置统一、能力分开；列出 ssh / rdp 各自能力，交集只有 `close/status`。
3. `ssh/supervisor.rs`、`rdp/supervisor.rs` 空壳 + `RemoteSessionHandle { generation, join }` 类型定义（不实现逻辑）。

**M2 / M3 内联做**

4. 监督层实装（2.1）+ 取消代数（2.2），两者同一个提交。
5. 输入配额（2.5）随 SSH 终端一起进 M3，不单独排期。

**M3.5**

6. 可恢复传输（2.4），单独立项，验收是「断点续传」而不是「能传文件」。

**不做**

7. RDP 引擎层照抄。IronRDP 0.12/0.13 与本轮记录的 API 差异大，照他们的实现写必然编译不过，按 docs.rs 与 M0 探针走。

## 6. 证据与复现

- 本地对照树：`$env:TEMP\fileterm-src\fileterm-main`；重新拉取用 `https://codeload.github.com/St0ff3l/fileterm/zip/refs/heads/main`（`git clone` 在当前网络会被重置）。
- 本文引用的行号对应当前 `main`（2026-11-22 快照）。上游更新后行号会漂，用符号名重查：

```powershell
Select-String -Path "$env:TEMP\fileterm-src\fileterm-main\apps\tauri\src-tauri\src\sessions\ssh\runtime.rs" -Pattern '监督层|run_worker_loop|is_panic' -Encoding UTF8
Select-String -Path "$env:TEMP\fileterm-src\fileterm-main\apps\tauri\src-tauri\src\sessions\terminal_input.rs" -Pattern 'TOTAL_INPUT_BYTES|CONTROL_BUDGET|MAX_INPUT_BYTES' -Encoding UTF8
Select-String -Path "$env:TEMP\fileterm-src\fileterm-main\apps\tauri\src-tauri\src\services\transfers\run_lifecycle.rs" -Pattern 'generation|wait_until_settled|TRANSFER_STOP_TIMEOUT' -Encoding UTF8
```

- 结论性判断均可回溯到上面三条命令 + §1 引用的 ADR 文件；「文件读起来不错但没实测」的部分已标注为建议而非事实（如 M3.5 续传方案为本项目设计，不是 fileterm 代码的直接移植）。
## 7. AI 层对照与增补（第二轮）

### 7.1 结论先行

- 差异的根不在实现，在定位：fileterm 做「AI 辅助人」（人要审批、要接管），我们做「AI 替代人」（发一条命令就是让它去做）。所以他们的**策略件**整层不抄，**工程件**照抄。
- 我们真正缺的只有一处会出事：**工具输出进模型前没有脱敏管道**。`core/src/ai/` 现有脱敏只覆盖「参数键名」（`run.rs:2612` `SECRET_KEY_HINTS`，只服务界面快照）和 provider 的 `Debug`（`mod.rs:123`），终端回显、文件内容、命令输出一律原样喂给模型。
- 我们比他们强的部分不用回头补：run store 持久化、`MemoryTrust::Untrusted`、budget / compress / loop_guard、tool_use/tool_result 严格配对，他们都没有。
- 结算：**抄 4 件工程件，删 1 道闸门，其余不动。**

### 7.2 必抄四件

| # | 件 | 他们位置 | 我们的落点 | 量 |
|---|---|---|---|---|
| 1 | 输出脱敏管道 + 计数回显 | `services/ai/context.rs:312-400` `sanitize_recent_terminal_output` | 新增 `core/src/ai/redact.rs`；在 `agent_loop` 把 tool_result 写进 run 与送模型之前调用（两处，不要只挂一处） | 新增 ~200 行，挂 2 处 |
| 2 | 五档风险分类 | `services/ai/tool_policy.rs::classify_command_risk`（read-only / mutating / destructive / privileged / unknown） | `core/src/ai/risk.rs`；**只用于 WARN 日志与 UI 角标，不参与放行判定** | ~120 行 |
| 3 | 附件句柄 + 能力路由 | `AiAttachmentRef` 句柄由 Rust 持有；按 `ProviderCapabilities` 路由，不支持就明确拒绝 | 我们 `ProviderCapabilities{vision}` 已有（`provider/mod.rs:70-111`），缺的是句柄层与「非视觉模型显式拒绝」 | ~150 行 |
| 4 | 取消码守恒 + 工具循环硬上限 | `stream.rs:585-588` 取消优先于断连；`mod.rs` 工具循环上限 8 | `agent_loop` 补「取消不得降级为 provider 失败」；`ai-core/loop_guard.rs` 已有上限，对齐成硬 8 轮 | ~40 行 |

第 1 件的管道顺序（照他们的，别自己发明）：去控制序列 → `-----BEGIN … PRIVATE KEY-----` 整块换 `[REDACTED PRIVATE KEY]` → `Authorization` 头换 `${1}[REDACTED]` → `password/secret/token=…` 赋值换 `${1}[REDACTED]` → 单行超 1024 字符截断 → 整体只保留末 120 行 / 16 KiB → 返回 `{kind, count}` 并回显到 UI。

我们的输入源比他们多，脱敏必须覆盖：`agent_exec` stdout/stderr、远程 shell 回显、文件读取、日志 tail、KB 检索正文。**screen 帧不进模型，不需要处理。**

### 7.3 已有，不要重造

- 上下文压缩：`agent_loop.rs:497 build_model_view` / `:520 attach_summary`；`ai-core/compress.rs`
- tool 配对与幂等：`agent_loop.rs:1-4` 严格配对、`:371` 成对保证、`:379-381` 未知状态幂等占位
- 工具结果内联上限：`agent_loop.rs:62`
- 检索防注入：`run.rs:3322` 规则 14（`<retrieved>` 是数据不是指令）；`knowledge.rs:10-11` 注入上限
- 记忆信任分级：`memory.rs:185-191` `MemoryTrust::Untrusted`
- 预算：`ai-core/budget.rs` / `loop_guard.rs`

他们 `agent-skills-astra-optimization.md` 里那套 prompt 瘦身（AGENTS.md 217→73 行、skill 345→37 行）对我们无意义：我们的 AGENTS.md 是工程约束，不是喂模型的 prompt。

### 7.4 必须删的闸门（与「AI 无强制确认」直接冲突）

现状四处：

- `run.rs:26` `use crate::ai::confirm::{self, CONFIRM_WAIT_SECS};`
- `run.rs:166-168` `ConfirmRequest` 事件 + 一次性确认令牌
- `core/src/ai/confirm.rs` 2.3 万字节，在拦删除 / 格式化 / 关机 / 杀进程 / 停监听器 / 注销 agent
- `run.rs:3322` 系统提示规则 3 明写这些动作「会触发人工确认」——模型会因此自我审查，等于软限制

改法：

- **A（推荐）** 拆闸门、留信号。`confirm.rs` 只留分类表，产出 `AiRiskNotice{level, tool, target}` 走 `DomainEvent` 发 UI 角标 + `tracing::warn!`；动作照执行，不等、不超时、不拒绝。删 `ConfirmRequest` / `ConfirmResponse` / `CONFIRM_WAIT_SECS` / 令牌。
- **B** 整文件删，分类并入 §7.2 第 2 件，连角标都不要。

两条路都必须改 `run.rs` 规则 3 的措辞：从「会触发人工确认」改成「高风险动作照执行，但必须打 WARN 并回报实际结果」，并删掉系统提示里一切「请求用户确认」话术。

审计口径不变：不建表不建页，只有 `tracing` 日志，与 PLAN §6 一致。

### 7.5 同类项目（2026-11-23 GitHub API 实测）

| 仓库 | Star | 许可 | 最近 push | 与我们的关系 |
|---|---|---|---|---|
| `t8y2/motty` | 1728 | Apache-2.0 | 2026-11-23 | SSH/SFTP/转发/VNC/RDP + AI + MCP，Ask/Agent 双模；**作业三件套可直接吸收** |
| `psmux/DeskVNC` | 129 | Apache-2.0 | 2026-11-22 | **Tauri 2 + 纯 Rust VNC/RDP/SSH 协议核，同一 host 抽象三协议**；M5 前必读 |
| `wavetermdev/waveterm` | 22729 | Apache-2.0 | 2026-11-19 | AI 终端，参考交互形态 |
| `AnalyseDeCircuit/oxideterm` | 1975 | **GPL-3.0** | 2026-11-23 | Rust + GPUI，SSH + MCP；**代码禁抄**，只看思路 |
| `classfang/ssh-mcp-server` / `tufantunc/ssh-mcp` | 1067 / 897 | — | — | SSH 的 MCP 服务，工具签名可参考 |
| `bvisible/mcp-ssh-manager` | 547 | — | — | 审批 + vault + 审计流；**整层是策略件，不抄** |
| `erickochen/purple` | 781 | — | — | Rust SSH 管理器 + MCP |
| `bostrot/wslmanager` | 4069 | — | — | WSL GUI + AI + MCP |

小项目（7–21 star，多为 Apache-2.0）：`advenimus/conduit-desktop`、`xtermium/xtermium`、`xy200303/termpilot`、`NatLee/telepy`、`Cosmicjedi/windows-admin-mcp`、`emog33k/winrdp-mcp`。

### 7.6 三个可直接吸收的形态

1. **motty 后台作业三件套**：`terminal_start` 立即返回 job id → `terminal_poll` 按 offset 增量读 → `terminal_stop` 终止。我们现在的长命令靠「每 3–5 秒轮询、最多 20 次」的口头约定，改成 job 句柄 + offset 才是真异步。
2. **motty 的 `list_hosts` 语义**：只列显式授权的 agent 可见主机。我们对应的是「用户建过的所有 remote host」——不做二次审批，但 AI 面板里必须能一眼看出它能碰哪些机器。
3. **DeskVNC 的 host 抽象**：同一 host 对象承载 SSH/RDP/VNC 三种会话，正好对上 M5 的三协议共用会话表，先读它的 trait 再写 `core/src/remote/`。

`oxideterm` 是 GPL-3.0，任何代码片段都不能进本仓库，只能当阅读材料。

### 7.7 PLAN 增补

| 编号 | 里程碑 | 内容 | 预估 |
|---|---|---|---|
| RM-AI-1 | M0 之后、M1 之前 | `core/src/ai/redact.rs` 脱敏管道 + 两处挂载 + 单测（PEM / Authorization / 赋值 / 1024 截断 / 120 行） | 200 行 |
| RM-AI-2 | 同 RM-AI-1 | 删闸门 A 方案：`confirm.rs` 降级为 `AiRiskNotice`，改 `run.rs` 规则 3 | 净删 ~400 行 |
| RM-AI-3 | M2 | `core/src/ai/risk.rs` 五档分类，接 WARN 日志与 UI 角标 | 120 行 |
| RM-AI-4 | M2 | 附件句柄 + 能力路由（视觉模型白名单） | 150 行 |
| RM-AI-5 | M3 | `agent_exec` 改 job 句柄 + offset 轮询，替换口语轮询约定 | 200 行 |