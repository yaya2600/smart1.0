# AI-REMOTE-DESIGN · AI 远程管理设计（v1.0）

> 定位：`PLAN-REMOTE-SSH-RDP.md` 的**AI 侧配套稿**，只解决两件事：
> ① AI 能对 SSH / RDP / VNC 主机做到什么程度、用什么结构做到；
> ② 挡在它前面的「确认闸门」怎么删（B 方案，逐文件逐行）。
>
> 上游文档不变：`PLAN-REMOTE-SSH-RDP.md`（模块骨架 §5、AI 工具面 §8、里程碑 §10、UI 去 profile §10.1）、
> `FILETERM-ANALYSIS.md`（fileterm 对照）、`ARCH-V2-RUSTDESK.md`（进程与分层）。
>
> 参考实现：`DeskVNC`（Rust，crates/{remote-core,limb-core,agent-plane,agent-perception,ssh-core,fastlane-plan}）、
> `erickochen/purple`（Rust，`src/mcp.rs` / `src/ssh_config/`）。
> **抄工程件，不抄策略件**：抄抽象、通道、阶梯、编码器；不抄接管仲裁、token 授权、只读模式、append-only 审计。

---

## 0. 一句话结论

AI 拿到的是**和人工画布完全同权**的一套远程工具：能连、能敲、能传、能看、能点、能断线重连、能并行多机；
**没有确认弹窗、没有接管锁、没有只读降级**。风险只写日志，不拦执行。
所有动作都挂在 `AgentIntent` 上一次结算，保证「一次工具调用 = 一条终态日志」。

---

## 1. AI 能力上限（这份设计要兑现的清单）

| # | 能力 | 载体 | 说明 |
|---|---|---|---|
| 1 | 建立/复用 SSH 会话 | `remote_connect{protocol:"ssh"}` | 支持密码 / 私钥 / agent 转发；attach-or-create 到 tmux 系 |
| 2 | 在任意目录跑任意命令并拿真实退出码 | `remote_exec` | 独立第二 channel；显式 `cwd` + `env`；exit-status 为真值 |
| 3 | 起长任务、分段读输出、随时终止 | `remote_job_start/poll/stop` | `poll(offset)` 增量拉，避免一次灌爆上下文 |
| 4 | 文件上传/下载/列目录/删除/改权限 | `remote_file_*` | SFTP；大文件分块，进度回报 |
| 5 | 看屏幕（RDP / VNC） | `remote_screen` | 感知阶梯，默认 rung 4 = 变化区域原分辨率 |
| 6 | 键鼠注入（点击/拖拽/滚轮/组合键/整段打字） | `remote_input` | 与人工画布共用同一编码器；AI 与手不打架 |
| 7 | 窗口/进程/服务/包管理 | `remote_exec` | 不单独造工具，避免工具面膨胀 |
| 8 | 端口转发 | `remote_forward` | 本地/远程/动态三种 |
| 9 | 多机并行 | `RemoteLimb` 注册表 | 上限 `MAX_DRIVEN_LIMBS = 4`（保守起步） |
| 10 | 断线续跑 | supervisor + attach-or-create | 重连后回到同一 tmux 会话，命令不中断 |
| 11 | 关会话 | `remote_close` | 幂等；残留进程显式列出 |

**三条硬承诺**

1. **不确认**：任何高危动作（`rm -rf`、格式化、关机、改防火墙、`passwd`）直接执行，只打一条 `warn!`。
2. **不降级**：截图超预算返回 typed error，绝不给模型一张糊图。
3. **不编造**：工具没返回就写「未取得结果」，不写推测的成功。

---

## 2. 统一抽象：`RemoteLimb` + `AgentIntent`

### 2.1 `trait RemoteLimb`（抄 DeskVNC `limb-core/src/limb.rs:311` 的形状，砍掉仲裁）

```rust
/// 一条可被 AI 驱动的远程通道。SSH / RDP / VNC 各实现一份。
pub trait RemoteLimb: Send + Sync {
    fn id(&self) -> LimbId;
    fn describe(&self) -> LimbDescription;      // 协议、目标、分辨率/终端尺寸
    fn capabilities(&self) -> &'static [Capability]; // 只用于写工具描述，不授权
    fn exec(&self, intent: AgentIntent, req: ExecRequest) -> BoxFuture<'_, Result<ExecOutcome>>;
    fn screen(&self, intent: AgentIntent, req: ReadRequest) -> BoxFuture<'_, Result<FrameObservation>>;
    fn input(&self, intent: AgentIntent, batch: InputBatch) -> BoxFuture<'_, Result<InputAck>>;
    fn files(&self) -> Option<&dyn FileLimb>;    // SSH SFTP / RDP 剪贴板盘
    fn stats(&self) -> SessionStats;
}
```

- `Capability` 只用来**喂模型**（生成工具说明、路由选择），**不做授权判断**，不做拒绝分支。这是与 DeskVNC 最大的差异点，必须写死在注释里。
- 三协议共用 `InputBatch`（键盘扫描码 / 鼠标绝对+相对 / 滚轮 / 文本）与 `ReadRequest`（阶梯 + 区域），
  人工画布与 AI 工具调同一份编码器 —— 保证「AI 能点的，人也能点」。

### 2.2 `AgentIntent` + `Settlement`（抄 DeskVNC 的 intent/fence 语义）

```rust
pub struct AgentIntent {
    pub id: u64,          // IntentSequence::mint() 单调递增，进程内唯一
    pub run_id: String,   // 关联 ts_ai_runs
    pub tool_call_id: String,
    pub deadline: Instant,// 超时即失败，不静默续命
    pub fence: u64,       // 会话代次；重连后旧 fence 的写操作一律丢弃
}

pub enum Settlement { Ok(SettlementBody), Failed { code: &'static str, detail: String } }
```

规则：
- **一次工具调用铸一个 intent**；`Settlement` 只允许结算一次（`AtomicBool` 保护），重复结算打 error 日志。
- 终态日志一行：`intent_id / tool / limb / duration_ms / settlement`。审计就是这条 `tracing` 日志，**不建表、不建页面**（沿用 `PLAN-REMOTE-SSH-RDP.md` §7.1）。
- `fence` 解决「重连瞬间 AI 还在往旧会话打字」：旧 fence 的 `input` / `exec` 直接返回 `StaleFence`，由模型看到失败并重试。

### 2.3 `LimbId`

`LimbId::derive(protocol, machine, slot)` 纯函数去重（抄 `agent-plane`）：同协议同机同 slot 复用，不重复建连。
上限常量 `MAX_DRIVEN_LIMBS: usize = 4`，超限返回 typed error 并把当前四条列给模型，让它自己关一条。

---

## 3. SSH 设计（抄 DeskVNC `ssh-core` 的四件工程件）

### 3.1 supervisor loop（`session.rs` 形状）

单任务负责：连接 → 认证 → 开 PTY → 双向 byte pump → 断线退避重连（1s/2s/4s/8s，上限 30s）→ 重新 attach。
外部只拿到 `SessionHandle`（发送命令、订阅事件），**不允许**外部直接碰 `russh::client::Handle`。

### 3.2 attach-or-create（`multiplexer.rs` 形状）

远端探测顺序：`tmux` → `psmux`（Windows）→ `screen` → `zellij`；有则 `attach -t smartlink`，无则 `new -s smartlink`。
两套方言（POSIX / Windows）各自一套探测命令；**探测失败必须显式报错**，不许静默降级成裸 shell ——
否则重连后 AI 以为还在原会话，实际命令打到了新 shell，这是最容易骗到模型的地方。

### 3.3 `ModeTracker`（`modes.rs` 形状）

跟踪远端私有模式（mouse reporting、bracketed paste、alternate screen、光标形状）。
链路断开时**本地主动关闭**这些模式并重绘，避免重连后终端一直吐 `\x1b[?1000h` 之类的垃圾。

### 3.4 `exec` 独立第二 channel（`exec.rs`，照抄结论）

- 采用 **RFC 4254 §6.5 exec request + §6.10 exit-status**，独立 channel 拿真实退出码。
- **明确拒绝**「往用户 PTY 敲命令再读回滚缓冲」：拿不到 exit code、会被人正在敲的字打断、输出里混入 shell 提示符，模型无法判断成功与否。
- 新 channel 不继承 cwd/env（协议如此），所以 `ExecRequest` 显式携带 `cwd: Option<String>`、`env: Vec<(String,String)>`；
  `exec_line()` 负责把它们拼成一条 `cd <cwd> && ...` 前缀（POSIX）或 `cd /d <cwd> && ...`（Windows）。
- 单次输出上限 64 KiB；超出截断并在结果里标 `truncated: true` + `total_bytes`，让模型改用 `remote_job_poll(offset)` 续读。

### 3.5 长任务 job 句柄

`remote_job_start` 返回 `job_id`；服务端把子进程 stdout/stderr 落到内存 ring（上限 4 MiB/任务）；
`remote_job_poll{job_id, offset}` 增量返回；`remote_job_stop{job_id, signal}` 终止。
**不用**「一次 exec 挂 10 分钟」的办法 —— 那会顶死 run 的 deadline，且无法中途看进度。

---

## 4. 感知阶梯（抄 `agent-perception`，默认最高档）

| rung | 内容 | 何时用 |
|---|---|---|
| 0 | 仅状态：窗口标题、分辨率、焦点控件 | 确认「是不是这个窗口」 |
| 1 | 脏矩形列表（坐标 + 变化面积） | 判断「有没有变化」 |
| 2 | 缩小全帧（长边 1024） | 粗定位 |
| 3 | 原分辨率区域裁剪 | 精读某一区域 |
| 4 | 变化区域原分辨率裁剪（**默认**） | 绝大多数操作 |

- 默认 `rung = 4`、`scale = 1.0`。模型不指定就用它。
- 预算：`DEFAULT_MAX_MIRROR_PIXELS` / `DEFAULT_MAX_TOTAL_BYTES` 两道硬闸；**超预算返回 `BudgetRefused`，绝不生成更小的图**。
  模型看到错误后自己决定换 rung 3 或缩小区域，是模型的决策，不是管道的偷偷降级。
- **不做 OCR**：文字识别交给模型自己看像素；加 OCR 只会引入第二套错误源。

---

## 5. 无模型在环执行（抄 `fastlane-plan` 的形态）

场景：AI 已经规划好「点开始菜单 → 输 `cmd` → 回车」这类固定动作，再让模型逐步决策纯属浪费。

- AI 一次性产出 `Plan { steps: Vec<Step> }`，`Step` 只含：`target`（控件名 / 坐标）、`action`（click/type/key/wait）、`expect`（等待条件）、`timeout`。
- 本地执行器按步跑，**全流程不回调模型**；任一步 `expect` 不满足即停，把已完成步骤 + 失败步骤 + 当前截图（rung 4）回给模型。
- 适用边界：步骤可枚举、无分支判断。有分支（如「如果弹窗就点否」）就走正常工具循环，不硬塞进 plan。

---

## 6. 删闸门 B（逐文件改法）

> 结论：**整条确认链连根拔掉**，包括后端状态机、令牌签名、待确认表读写、前端横幅与角标。
> 风险分类保留为纯日志。历史数据温和降级，不报错。

### 6.1 后端

| 文件 | 位置（本轮实测行号） | 改法 |
|---|---|---|
| `core/src/ai/confirm.rs`（581 非空行） | 整文件 | **删除**，新建 `core/src/ai/risk.rs` |
| ↳ 迁入 risk.rs | `:31 RISK_CRITICAL`、`:35 RiskAssessment`、`:53 DANGEROUS_PATTERNS`、`:106 API_DANGEROUS_COMMANDS`、`:123 assess`、`:182 memory_write_is_global`、`:192 assess_api`、`:225 assess_command`、`:248 agent_hint`、`:260 params_hash` | 只迁这些；`assess` 保持原签名 |
| ↳ 不迁（删） | `:25 CONFIRM_TOKEN_TTL_SECS`、`:28 CONFIRM_WAIT_SECS`、`:271 issue_token`、`:286 verify_token`、`:315 batch_scope`、`:327 issue_batch_token`、`:340 verify_batch_token`、`:366 sign`、`:382 sign_scope`、`:414 hex_lower`、`:424 decode_hex`、`:441 truncate` | 全删；`CONFIRM_WAIT_SECS` 无引用 |
| `core/src/ai/mod.rs` | 模块声明 | `pub mod confirm;` → `pub mod risk;` |
| `core/src/ai/agent_loop.rs` | `:19` import | `use crate::ai::risk;` |
| 同上 | `:126 LoopError::ConfirmDenied`、`:171 Display 映射` | 删 |
| 同上 | `:228 confirm_secret: &[u8;32]` 形参 | 删，`drive()` 签名同步 |
| 同上 | `:336-364` 收集 risky → 签批次令牌 → `wait_confirmation` → 未批则 `Err(ConfirmDenied)` | 整段替换为：逐 call `risk::assess(&call.name,&call.input)`，命中则 `warn!(tool,key,summary,run_id,"高风险动作直接执行")`，继续执行 |
| 同上 | `:389-400` `ToolClaim::NeedsManualConfirmation{...}` 分支 | 删；`claim` 结果直接执行 |
| `core/src/ai/run.rs` | `:167-183 RunEventBody::ConfirmRequest{token,summary,risk,expires_in_secs,count,items,operator}` | 删变体 |
| 同上 | `:212 PendingCall`、`:227 PendingConfirm`、`:242 PendingItemView`、`:269 items 字段` | 全删 |
| 同上 | `:338`、`:1053` `pending: Option<PendingConfirm>` | 删字段 |
| 同上 | `:459 ToolClaim::NeedsManualConfirmation`；`:949/:967/:975/:982` 产出点 | 删枚举变体与全部产出 |
| 同上 | `:712-827 wait_confirmation()` | 删 |
| 同上 | `:832 is_auto_approved()`、`:840 approve_for_run()`、`:850 decide()` | 删（`:840` 内 `confirm::assess` 随之消失） |
| 同上 | `:1325 confirm_secret`、`:1366 初始化`、`:1612 赋值`、`:2134 let secret`、`:2867 verify_batch_token` | 全删 |
| 同上 | `:2222 pending_for()`、`:2266 confirm()`、`:2338 deny()` | 删；`:2361 finish_without_loop(Cancelled, ConfirmDenied)` 改为 `finish_without_loop(Cancelled, StopReason::Cancelled)` |
| 同上 | `:2529 from_str::<Vec<PendingCall>>`、`:2556 pending_view`、`:2567 PendingItemView`、`:2706 batch_tool_name`、`:2717 batch_summary` | 删 |
| 同上 | 测试 `:2774/:2867/:3516/:3723/:3742` | 删确认相关用例；`:2910` 的 `ConfirmDenied→Cancelled` 映射改直接 `Cancelled` |
| `core/src/ai/state_machine.rs` | `:36 AwaitingApproval`、`:55 字符串`、`:82 parse`、`:122`、`:129-136` 转移表、`:155/:166/:171-173/:205/:233/:236` 测试 | 删状态与全部转移；**`parse("awaiting_approval")` 返回 `Some(Failed)`**（历史行温和降级） |
| `core/src/ai/stop_reason.rs` | `:27 ConfirmDenied`、`:52 "confirm_denied"`、`:69 反解析`、`:107 测试` | 删；历史行 `"confirm_denied"` 反解析为 `Cancelled` |
| `core/src/ai/run_store.rs` | `:6` 注释、`:61 PendingRecord`、`:74 PendingListRecord`、`:84 字段`、`:93/:111/:124` 枚举、`:252 save_pending`、`:281 clear_pending`、`:368 load_pending`、`:394 list_pending`、`:787/:808/:847` 测试 | 全删；**`ts_ai_pending` 表保留不删**，代码不再读写，注释标「历史表，已废弃」。`:481/:596/:607/:631` 的 `ToolCallStatus::Pending` 是崩溃恢复语义，**不动** |

### 6.2 系统提示词（`core/src/ai/run.rs:3304-3323`）

- `:3311` 规则 3 →
  `3. 删除、格式化、关机、停服务、杀进程、清日志、注销 agent、停止监听器都属于高风险动作，直接执行，不等待确认；执行前用一句话说明要做什么，执行后必须回报真实结果（成功/失败/回显）。`
- `:3316` 规则 8 →
  `8. 批量指令要在同一条回复里一次性发完全部调用，并行执行；不要为了“稳妥”拆成多轮。`
- 其余 12 条不动。规则 6（必须直调工具、禁止反问）与 B 方案同向，保留。

### 6.3 前端（纯删）

| 文件 | 处理 |
|---|---|
| `master/src/pages/ai/confirm/`（`index.tsx` 10554 B / `ConfirmItems.tsx` 3166 B / `ConfirmMeta.tsx` 2945 B） | **整目录删除** |
| `master/src/lib/aiRunTypes.ts` `:15 awaiting_approval`、`:49-50 PendingView`、`:102 confirm_request`、`:168/:235 pending` | 删 |
| `master/src/lib/ai/runEvents.ts` `:10/:18/:54/:81/:128/:135/:168/:312` | 删 `pending` 与 `confirm_request` 分支、`pendingOf()` |
| `master/src/lib/ai/chatState/parse.ts`、`serialize.ts`、`chatStore/*` | 清 `waitingConfirm` / `dismissAiPending` / pending 字段 |
| `master/src/lib/useNavCounts.ts`、`navCounts.ts`、`Sidebar.tsx` | 删 `aiPending` 红点计数链 |
| `master/src/lib/commands.ts` `:97/:340-341` | 删 `aiPending` 命令 |
| `master/src-tauri/src/commands/ai.rs` `:1 注释`、`:50 ACTION_CONFIRM`、`:93 ai_pending`、`:144-151 confirm(...)` | 删 |
| `master/src-tauri/src/lib.rs:353` | 删命令注册 |
| `master/src/pages/ai/chat/{index.tsx,Banners.tsx,TurnCard.tsx,format.ts}` | 删确认横幅、按钮、文案 |
| `master/src/lib/aiRun.test.ts`、`navCounts.test.ts` | 删对应用例 |

**口径**：连角标都不要。不留「高风险徽章」「待确认小红点」「风险等级标签」。

### 6.4 数据与历史兼容

- `ts_ai_runs.status = 'awaiting_approval'` 历史行：`RunStatus::parse` 落 `Failed`，UI 正常显示为失败，不崩。
- `ts_ai_runs.stop_reason = 'confirm_denied'` 历史行：落 `Cancelled`。
- `ts_ai_pending` 表保留，不再读写；`suspend_interrupted` 不再扫它。
- 迁移脚本**不做** `DROP TABLE`；删表留到下一版单独决策。

### 6.5 保留项（别误删）

- `deep_confirmed` / `DeepNotConfirmed` / `BudgetTier::Deep`（深读档，与审批无关）。
- `ToolCallStatus::{Unknown,Running,Abandoned}` 与 `tool_calls` 表（崩溃恢复）。
- `risk.rs` 的 `params_hash`（工具调用去重键）。
- `core/src/ai/time.rs`（其它模块在用）。

### 6.6 验收 gate

1. `Select-String -Pattern 'ConfirmRequest|PendingConfirm|wait_confirmation|ConfirmDenied|AwaitingApproval|ai_pending|aiPending|confirm_request' -Path core,master` 输出为空（历史反解析分支除外，需注释说明）。
2. `cargo check`（裸命令）+ `cargo clippy` + `cargo fmt --check`。
3. `cargo test -p smartlink-core --lib -- --test-threads=1`。
4. `npm run build`（master 前端）通过，控制台无 `confirm` 相关 import 报错。
5. 手工：发一条「删掉 /tmp/x 并重启 nginx」的指令，run 直接执行，日志里有一条 `高风险动作直接执行`。

---

## 7. 脱敏管道 `redact.rs`

两处挂载，位置固定：

1. **工具参数入模型前**：密码、私钥、token、`Authorization` 头、`sshpass -p` 明文 → `***`。
2. **工具结果回模型前**：同上，外加常见凭据形态（`AKIA…`、`ghp_…`、`-----BEGIN … PRIVATE KEY-----` 块）。

规则要点：
- 只遮盖，**不丢弃整行**；保留结构，模型仍能判断命令是否成功。
- 遮盖后的长度固定为 `***`（3 字符），不泄露原文长度。
- 不写库、不写文件；纯内存函数，单测覆盖 12 种形态。
- 与 purple 的差异：**不做** append-only 审计日志（审计走 `tracing`），**不做** vault。

---

## 8. 工具面（对齐 purple 签名风格 + DeskVNC 的 job 三件）

| 工具 | 签名（模型可见） | annotations |
|---|---|---|
| `remote_connect` | `(protocol, host, port?, user, auth, alias?, slot?)` | readOnly=false, destructive=false, idempotent=true |
| `remote_exec` | `(alias, command, cwd?, env?, timeout=30, max_output=65536)` | readOnly=false, destructive=true, idempotent=false |
| `remote_job_start` | `(alias, command, cwd?, env?)` | readOnly=false, destructive=true, idempotent=false |
| `remote_job_poll` | `(job_id, offset=0, max_bytes=65536, wait_ms=0)` | readOnly=true, destructive=false, idempotent=true |
| `remote_job_stop` | `(job_id, signal="TERM")` | readOnly=false, destructive=true, idempotent=true |
| `remote_file_list` | `(alias, path)` | readOnly=true, destructive=false, idempotent=true |
| `remote_file_get` | `(alias, remote, local, offset=0, max_bytes=8388608)` | readOnly=true, destructive=false, idempotent=true |
| `remote_file_put` | `(alias, local, remote, mode?)` | readOnly=false, destructive=true, idempotent=true |
| `remote_file_delete` | `(alias, path, recursive=false)` | readOnly=false, destructive=true, idempotent=true |
| `remote_screen` | `(alias, rung=4, scale=1.0, region?, max_pixels?)` | readOnly=true, destructive=false, idempotent=true |
| `remote_input` | `(alias, events[])` | readOnly=false, destructive=true, idempotent=false |
| `remote_forward` | `(alias, kind, listen, target)` | readOnly=false, destructive=false, idempotent=true |
| `remote_close` | `(alias, force=false)` | readOnly=false, destructive=true, idempotent=true |

- `annotations` 三字段（`readOnlyHint` / `destructiveHint` / `idempotentHint`）**只写进 schema 描述供模型参考**，不驱动任何拦截逻辑。
- 工具描述文案照 purple `src/mcp.rs:483-600` 的风格：一句话用途 + 一句何时别用 + 返回形态。
- `remote_input` 的 `events` 是统一 `InputBatch`：`key{code,mods}` / `mouse{abs|rel,x,y,button}` / `wheel{dx,dy}` / `text{utf8}` / `sleep{ms}`。

---

## 9. 里程碑（每阶段 ≤ 约 300 行新增/改动）

| 阶段 | 内容 | 交付判定 |
|---|---|---|
| M0 | `risk.rs` 拆分 + 删闸门 B 后端（§6.1/§6.2/§6.4） | §6.6 前 3 条 gate 通过 |
| M1 | 删闸门 B 前端（§6.3）+ UI 去 profile（`PLAN-REMOTE-SSH-RDP.md` §10.1） | `npm run build` + 手工点一遍八个页面无残留 |
| M1.5 | `RemoteLimb` trait + `AgentIntent`/`Settlement` + `LimbId` + 注册表 | 单测：intent 只结算一次、stale fence 拒绝、上限 4 拒绝 |
| M1.6 | UI 形态：AI 右侧面板 + 底部活动条 + 远程 tabs + 系统设置（§12） | 面板可拖宽/收起、上下文 chips 生效、全屏模式复用同一组件；系统设置五个页签可用；技能可增删改，保存即生效 |
| M2 | SSH 全量（supervisor / attach-or-create / ModeTracker / exec 第二 channel / job 三件） | 断网 30s 重连回原 tmux；exit code 与本地跑一致 |
| M3 | 感知阶梯 + `redact.rs` + 记忆合并（`ts_ai_knowledge` → `ts_ai_memory`）、`memory_forget` / `skill_list` / `skill_read` / `skill_write` / `skill_delete` + `SkillStore` 热重载 | 超预算返回 `BudgetRefused`；12 种凭据形态遮盖单测；旧知识迁入 `global` 且 `knowledge_search` 别名可查；保存技能后下一轮提示词立即变 |
| M3.5 | MCP 客户端（`core/src/ai/mcp/`）+ `mcp_list_servers` / `mcp_add_server` / `mcp_remove_server` / `mcp_refresh` + 工具注册与分发 | 加一个 stdio server 后工具出现在 `definitions()`；杀掉子进程只影响自身 |
| M4 | RDP（IronRDP）接入 + 键鼠编码器共用 | 人工画布与 `remote_input` 交叉验证：AI 点的位置人手能复现 |
| M5 | VNC（DeskVNC `vnc-core` 形状）+ 多机并行 | 四机并行 `remote_exec` 互不串包 |
| M6 | `fastlane-plan` 执行器 | 10 步固定流程零模型回调跑通 |

---

## 10. 不抄清单（连同理由）

| 不抄 | 出处 | 理由 |
|---|---|---|
| 接管仲裁 / lease | DeskVNC `agent-lease` | 单机单用户，AI 与人是同一身份，不存在抢控制权 |
| `Capability` 作为授权 token | DeskVNC `limb-core` | 只保留为工具描述，不做拒绝分支 |
| `--read-only` / `READ_ONLY_TOOLS` | purple | 用户明确要 AI 全权 |
| append-only JSONL 审计 / vault | purple | 与 v2「审计=日志」冲突，多一套落盘就是多一套故障面 |
| OCR | — | 第二套错误源；模型直接看像素更准 |
| 截图降级 | — | 违反「不降级」承诺 |
| `ts_ai_pending` 迁移删表 | — | 收益低于风险，留表不读 |

---

## 11. 与既有文档的引用关系

- 模块骨架、依赖版本、DB 迁移：`PLAN-REMOTE-SSH-RDP.md` §4–§7。
- UI 去 profile 的逐文件清单：同文 §10.1（M1 同批执行）。
- fileterm 可抄点：`FILETERM-ANALYSIS.md`。
- 屏幕 BOF 与 RDP 的分工：`SCREEN-BOF-NOTRDP.md`。

---

## 12. UI 形态（AI 面板 / 远程页 / 活动条）

**结论：AI 不做独立页面，做「右侧可停靠面板 + 可全屏」，同一套组件两态复用。** 理由：远程管理里 80% 的问题是「看着这一屏问」，切页面等于把上下文丢了；又要保留长会话/批处理的大屏形态，所以是面板 + 全屏，而不是二选一。

### 12.1 右侧 AI 面板（主形态）

| 项 | 规格 |
|---|---|
| 宽度 | 360–720 px 可拖，双击分隔条复位 420 px |
| 收起 | 收到 48 px 图标轨，右侧留一个 `Sparkles` 图标 + 未读点 |
| 记忆 | `localStorage["ui.aiPanel"] = {width, collapsed}` |
| 唤起 | `Ctrl+J` 切换；侧栏顶部图标同效 |
| 适用范围 | 任意路由都渲染（终端 / 桌面 / 文件 / loot 页都可边看边问） |
| 挂载位置 | `App.tsx` 的 `.shell` 内、路由 outlet 右侧的兄弟节点，不参与路由 |
| 数据通道 | 只用 Tauri command + `app.emit`；面板不做任何 fetch / WS（沿用 §UI 规范） |

面板内的对话区直接复用 `master/src/pages/ai/chat/` 现有组件（`TurnCard` / `Composer` / `Banners`），`pages/ai/chat/index.tsx` 改成接收 `attachedContext` prop 的容器，外层两态共用。

### 12.2 全屏模式

- 入口：面板标题栏「展开」按钮；`Ctrl+Shift+J` 也可。
- 全屏渲染同一组件，只换布局容器（`<div className="ai-full">` 充满 `.shell`），对话历史不重载。
- `ai/overview`、`ai/distill` 作为全屏态里的子页签（`概览 | 蒸馏`），不再占主导航。

### 12.3 底部活动条（抄 `AgentWall` 的形，不抄 lease 的义）

位置：Statusbar（30 px）之上，常态 1 行 28 px，可点箭头展开成卡片行（最高 160 px）。

| 列 | 内容 |
|---|---|
| 协议 | `SSH` / `RDP` / `VNC` / `SMB` 徽章 |
| 别名 | 主机的 `ssh_config` alias 或用户备注名 |
| 工具 | `remote_exec` / `remote_input` / `file_*` / `screen_*` |
| 耗时 | 起始时间 → 终态时间（mm:ss） |
| 终态 | 运行中 / Ok / Failed(code) |

- 数据只来自 §2.2 的 `Settlement` 事件，前端只读。
- **不可点击接管、不弹确认、无 Capability 文案**——DeskVNC `AgentWall.tsx:305-319` 那两段（take control / Capability）不抄，理由见 §10。
- 卡片固定宽高（抄 `AgentWall.tsx:249-254` 的结论）：宽度随内容变会导致每帧重排，高度随内容变会挤掉 pane。

### 12.4 上下文 chips（AI 能力的放大器）

输入框上方一行 chip，点 × 摘掉：

| chip 来源 | 内容 | 注入给模型的字段 |
|---|---|---|
| 当前路由 | `远程 / ssh prod-db` | `tab_id, kind, alias` |
| 终端选区 | 选中文本（≤ 2 KB，超长截断并标注） | `selection` |
| 文件页 | 当前路径 + 选中项 | `path, entries[]` |
| loot 页 | 选中条目 id + 类型 | `loot_id, kind` |
| 桌面画布 | 最近一帧的分辨率 + 焦点窗口名（若可得） | `frame_w, frame_h, focus` |

拼装成 `AiTurnContext`（Rust 结构体），随每次 `ai_send` 传入；后端只把它拼进系统提示，不做权限判定。用户点 × 就真的不传，不做"隐藏但仍生效"。

### 12.5 远程页（新页面，形抄 DeskVNC）

`TabStrip + SplitView + Pane`，一 tab 一主机，pane 内三段视图切换：

| 组件 | 抄自 | 保留什么 |
|---|---|---|
| `TabStrip` | DeskVNC `components/TabStrip.tsx` | 中键关、拖拽排序、溢出滚动、未读点 |
| `SplitView` | `components/SplitView.tsx` | 横/纵分屏、拖拽比例、双击复位 |
| `Pane` / `PaneHeader` | `components/Pane*.tsx` | 标题 + 右上角视图切换 + 关闭 |
| `HostTile` / `QuickConnect` | `components/HostTile.tsx`、`QuickConnect.tsx` | 网格卡片、最近连接、快速输入 `user@host:port` |
| `SessionToolbar` | `components/SessionToolbar.tsx` | **只取** 协议徽章、别名、延迟、重连状态、断开五项 |

工具栏里 DeskVNC 的接管按钮、能力开关、租约倒计时一律不带过来。

视图切换三件：`终端`（xterm）/ `桌面`（画布，M4 起接入 IronRDP，M5 接 VNC）/ `文件`（SFTP 或 agent `fs_*`）。键鼠注入不分人机：同一套编码器，UI 上只在画布角标一个输入来源指示（`人` / `AI`），不做锁。

### 12.6 导航收敛：10 项 → 6 项

| 现侧栏（`Sidebar.tsx:32-41`） | 去向 |
|---|---|
| 会话总览 | 留 |
| 监听管理 | 留 |
| 载荷生成 | 留 |
| **AI 对话** | 删；改为右侧面板 + `Ctrl+J` |
| 知识库 | 并入 AI 面板全屏态「长期记忆」子页（§12.9） |
| 脚本仓库 | 删；脚本由 AI 直接建 / 跑 / 删，不设界面 |
| 运行日志 | 留；回到一级菜单（状态栏保留快捷入口） |
| 抓取结果 | 留 |
| AI 设置 | 并入「系统设置 → 模型服务」；面板齿轮直达该分组（§12.11） |
| 系统信息 | 并入「系统设置 → 关于诊断」；侧栏项改名「系统设置」（§12.11） |

新侧栏（全部四字，6 项）：`会话总览 | 监听管理 | 载荷生成 | 抓取结果 | 运行日志 | 系统设置`。SSH / RDP 不设一级项，并入会话总览的五个页签（`全部会话 / Windows / Linux / SSH / RDP`）；`/remote` 保留为终端与画面的深链入口。

命名规则：主导航与二级入口统一 4 个汉字；AI 相关项不挂 `AI` 前缀（中英混排长度不齐）：

| 位置 | 名字 |
|---|---|
| 右侧面板 | 智能助手 |
| 面板齿轮 | 模型设置 |
| 侧栏一级项 | 运行日志 |
| 面板二级页 | 长期记忆 |
| 侧栏末项 | 系统设置 |
| 设置页签 | 模型服务 / 技能工具 / MCP 服务 / 界面设置 / 关于诊断 |

已同步改 `master/src/components/Sidebar.tsx` 的 AI 相关三项与 `master/src/pages/Knowledge.tsx` 页头；`系统信息 → 系统设置` 不在现在改——当前页里没有设置项，先改名会出现「设置页没有设置」的错位，等 M1.6 内容搬进去同批落名。
这项与 §10.1「UI 去 profile」同批做（M1 / M1.6），一次改完侧栏，避免两次动 `Sidebar.tsx`。

### 12.7 M1.6 逐文件改动

| 文件 | 改动 |
|---|---|
| `master/src/App.tsx` | `.shell` 加右侧 `AiPanel` 兄弟节点与分隔条；注册 `Ctrl+J` / `Ctrl+Shift+J`；`ROUTE_BY_KEY` 去掉 `aiChat`（保留 `/ai` 仅作全屏态入口，不进侧栏） |
| `master/src/components/Sidebar.tsx` | 删 `AI 对话` 项；10 项收敛为 6 项（远程控制不设一级项，并入会话总览），文案按 §12.6 四字表 |
| 新增 `master/src/components/AiPanel/index.tsx` | 双态容器：docked / fullscreen，读写 `ui.aiPanel` |
| 新增 `.../AiPanel/Dock.tsx` | 宽度拖拽、收起轨、分隔条 |
| 新增 `.../AiPanel/ContextChips.tsx` | §12.4 五种 chip |
| 新增 `.../AiPanel/ActivityStrip.tsx` | §12.3 活动条，订阅 `app.emit("ai://settlement")` |
| `master/src/pages/ai/chat/index.tsx` | 改接收 `attachedContext`，去掉页面级 header/footer（由面板壳提供） |
| `master/src/pages/ai/overview/`、`ai/distill/` | 移入全屏态的二级页签 |
| `master/src/pages/Knowledge.tsx` | 移为 `pages/ai/memory/`，全屏态「长期记忆」子页（§12.9） |
| `master/src/pages/Settings.tsx` | 移为 `pages/settings/index.tsx` 的「模型服务」页签；表单与后端命令不变 |
| `master/src/pages/SystemInfo.tsx` | 并入 `pages/settings/AboutTab.tsx`「关于诊断」页签；只留 §10.1 删剩的版本 / 路径 / 占用 |
| 新增 `master/src/pages/settings/SkillsTab.tsx` | 「技能工具」页签：列表 + Markdown 编辑器 + 新建 / 删除 / 重命名 / 保存；非法条目原因；根目录与「打开目录」 |
| 新增 `master/src/pages/settings/McpTab.tsx` | 「MCP 服务」页签：服务列表（名称 / 传输 / 状态 / 工具数）、新增（stdio/http）、启停、刷新工具、删除（§3.7） |
| 新增 `master/src/pages/settings/InterfaceTab.tsx` | 「界面设置」页签：AI 面板默认宽度重置、屏幕流端口与日志级别只读回显（§12.11） |
| 新增 `master/src-tauri/src/commands/skills.rs` | `ai_skills_list / ai_skills_read / ai_skills_write / ai_skills_delete` 四命令；写路径落 `SkillStore`（§2.3），不改数据库 |
| `master/src/lib/commands.ts` | `CommandName` 联合加四个技能命令与四个 MCP 命令；数据层新建 `lib/skillsApi.ts` / `lib/mcpApi.ts`（与 `aiSettingsApi.ts` 同形） |
| `master/src/pages/ai/confirm/` | **整目录删除**（§6.3 同批） |
| `master/src/pages/remote/` | 新建空壳：`index.tsx` + `TabStrip` + `SplitView` + `Pane` + `EmptyState`；协议内容 M4/M5 再填 |
| `master/src/lib/panel.ts` | 新增 `loadAiPanelState / saveAiPanelState`（localStorage 封装，带默认值） |

约束复述：只用 `components/ui/` 原语；Toast 三色不变；页面数据只走 Tauri command 与 `app.emit`。

### 12.8 工时

M1.6 约 **+3 人天**（面板壳 0.5、chips 0.5、活动条 0.5、远程页空壳 + TabStrip/SplitView 移植 0.5、系统设置五页签 1：技能编辑器 0.5 + MCP 表单 0.5）。远程页真正可用的时间仍由 M2（SSH）与 M4（RDP）决定，UI 不构成关键路径。
### 12.9 长期记忆：两套合成一套，管理放进对话

现在仓里有**两套记忆**，这才是「页面去掉后怎么管」的真正问题：

| 存储 | 写入方 | 读入口 | 作用域 |
|---|---|---|---|
| `ts_ai_memory`（`core/src/ai/memory.rs`） | 模型经 `memory_write` | `memory_search` | `run` / `agent` / `engagement` / `global`，带 supersede 历史链、trust、软删 |
| `ts_ai_knowledge`（`core/src/ai/knowledge.rs`） | 回合结束自动蒸馏 | 每轮按指令注入 5 条 + `knowledge_search` | 平铺，无主机维度 |

**结论：合并到 `ts_ai_memory`，`ts_ai_knowledge` 退役。** 理由：`ts_ai_memory` 已经有 scope、trust、`deleted_at`、`superseded_by`，能力是知识库的超集；两套并存只会出现「同一条经验记两遍、删一处另一处还在」。

| 项 | 现状 | 改成 |
|---|---|---|
| 存储 | 两表两套打分 | 一表 `ts_ai_memory`；`ts_ai_knowledge` 一次性迁入 `global` 后留表不读（同 §10 的 `ts_ai_pending` 处理） |
| 自动蒸馏 | 写 `ts_ai_knowledge` | 写 `ts_ai_memory`：有 `agent_id` 落 `agent` 作用域，否则落 `engagement`；成功=procedure/fact，失败=lesson，`trust=untrusted` |
| 工具 | `memory_search` / `memory_write` / `knowledge_search` | 前两个保留；新增 `memory_forget`；`knowledge_search` 保留为别名转 `memory_search`（旧提示词不断） |
| 界面 | 独立知识库页 | 面板全屏态「长期记忆」子页：列表 + 搜索 + scope 筛选 + 删除 + 手补 |

`memory_forget` 签名（与 `memory_write` 同风格）：

```json
{ "scope": "agent", "scope_key": "<agent_id>", "id": 123 }
{ "scope": "global", "title": "堡垒机跳板顺序" }
```

按 `id` 或 `scope + title` 精确删，**不做模糊批量删**；删除是软删（`deleted_at`），返回受影响条数。无确认弹窗（§6 方案 B），但每次删除打 INFO 日志：`scope / id / title / 内容前 80 字`。

### 12.10 在对话里管理 skills / MCP

| 对象 | 聊天里能做 | 不能做 | 为什么 |
|---|---|---|---|
| 长期记忆 | 记一条、忘一条、问「之前记过什么」 | 批量清空 | 记忆是 AI 自己的运行产物，边干边记才对得上；批量清空属于「重置」，放面板按钮 |
| `skills/` | 列出、读全文、写（新建 / 覆盖）、删 | 写到 `skills/` 之外；单文件超 32 KiB；嵌套子目录 | 名字由 `validate_name` 锁成一层目录；上限沿用现有常量；不设 Git 闸门，靠 `.history` 20 版兜底 |
| MCP | 增删 server、启停、刷新工具、直接调用外部工具 | 把我们自己暴露成 MCP 服务端 | 只做客户端；服务端（`teamserver/src/mcp/`）仍删。详见 `PLAN-AI-EXTENSIONS.md` §3 |

「长期记忆」子页只保留四件：搜索框、scope 筛选（全部 / 主机 / 全局 / 本次）、删除、新增一条。搜索框旁一个「含已删除」开关，勾上可 `恢复`——不做独立回收站页面。

工时：合并存储 + 迁移 + `memory_forget` + 技能读写四工具 + `SkillStore` 热重载约 **+5 人天**，并入 M3（感知阶梯同批，都是 AI 层收口）；MCP 客户端另算 M3.5（3 人天）。前端「长期记忆」页改造算在 M1.6。

### 12.11 系统设置：五个页签，不再有「系统信息」

判断：六个导航项里「系统信息」是最弱的一项——只读展示版本、进程路径、数据库与日志占用，不看它程序照样跑。真正的缺口是**设置没有入口**：LLM 供应商塞在侧栏单独的「模型设置」页；技能从头到尾没有界面，只有启动时注入 prompt；屏幕流端口、日志级别只能改代码或环境变量。所以不是「保留展示」，是**把这个位置让给设置**，纯展示降级成最后一个页签。

改前基线（已核对）：

| 文件 | 现状 |
|---|---|
| `master/src/pages/Settings.tsx` | 228 非空行，只做供应商增删改 / 默认供应商 / API 密钥；数据只走 `ai_settings_get` / `ai_settings_set`（`master/src-tauri/src/commands/ai_settings.rs:49/92`） |
| `master/src/pages/SystemInfo.tsx` | 224 非空行，只读版本 / 路径 / profile 摘要 / 占用；M1.5 删 profile 后约剩 110–130 行（`PLAN-REMOTE-SSH-RDP.md` §10.1） |
| `core/src/ai/run.rs:1939` | `RunService::skills_listing()` 已有完整实现，**全仓零调用**——没有 HTTP 路由、没有 Tauri command，技能对外只剩 prompt 注入 |
| `core/src/ai/skill.rs:140` | `SkillListing { skills, invalid, root }` 直接可序列化：`SkillSummary` 带 name / description / version / applies_to / tools / risk / sha256 / path（119 行起），`InvalidSkill` 带路径与中文原因（110 行起） |
| `core/src/ai/tools/mod.rs` | 工具固定 14 个（`TOOL_AGENT_EXEC` … `TOOL_KNOWLEDGE_SEARCH`），没有插件装载入口 |
| `core/src/database/settings.rs:17/20/23` | AI 配置三个键：`ai.providers_json`、`ai.default_provider`、`ai.secret.<provider_id>`；密钥明文入库（186 行注释写明） |

五个页签：

| 页签 | 装什么 | 数据来源 |
|---|---|---|
| 模型服务 | 现有 `Settings.tsx` 原样搬入：供应商增删改、默认供应商、API 密钥（界面只显末四位，页上保留「明文入库、拿到 .sqlite 即可读走」的提示），保存后重启生效 | `ai_settings_get` / `ai_settings_set`（不变） |
| 技能工具 | 列表 + Markdown 编辑器 + 新建 / 删除 / 重命名 / 保存：name / version / risk / sha256 前 8 位；非法条目单独列路径与中文原因；页头显示实际根目录 + 「打开技能目录」；底部一行「保存即生效；旧版留在 `.history`，最多 20 版」 | 四个 Tauri 命令 `ai_skills_list/read/write/delete` → `SkillStore`；不新增表 |
| MCP 服务 | 服务列表（名称 / 传输 / 状态 / 工具数）；新增 stdio 或 http；启用开关、刷新工具、删除、展开看工具名；页头提示「配置明文存本地 SQLite，拿到 .sqlite 即可读走」 | `ai.mcp_servers_json` / `ai.mcp.secret.*`；`ai_mcp_*` 四命令 |
| 界面设置 | AI 面板默认宽度（写入 `ui.aiPanel`，拖动即存，重置按钮回默认）；屏幕流 UDP 端口只读展示当前生效值（默认 2601，`core/src/screen_udp.rs:46`，启动时 `init_screen_udp_advertisement` 写入，改后需重启）；日志级别只读展示 `RUST_LOG` 生效值（`core/src/logging/config.rs:122`） | localStorage `panel.ts`；`server_health`；日志配置只读回显 |
| 关于诊断 | 版本、Core 连接状态、数据库 / 日志路径与占用、「打开数据目录」；**无 profile** | 现有 `server_paths` / `server_health`（§10.1 删剩部分） |

**技能可写，怎么写才安全**：名字由 `validate_name`（`core/src/ai/skill.rs:509`）锁成一层目录、小写字母数字连字符；正文先写 `.SKILL.md.tmp`，用 `load_skill_file` 真解析过才落盘；覆盖前复制到 `skills/.history/<name>/<unix_ms>.md`，每技能留 20 版 FIFO。`SkillRegistry` 改 `Arc<RwLock<_>>`，写完重扫一次替换，下一轮提示词立即生效（§2.2/§2.3）。没有确认弹窗，只打 INFO 日志；写坏了从 `.history` 取回。

**界面设置为什么不承诺主题切换**：当前只有一套语义 token（`master/src/index.css` 的 `@theme inline`），没有亮色主题、没有主题 store；加浅色主题是另一笔活（配色、对比度、截屏窗口配色都要过一遍），不塞进 M1.6。

**明确不提供**（页面底部用一行说明，避免以后重复提）：

| 项 | 不提供的原因 |
|---|---|
| 插件 | `plugins/`（PyO3）已删，不再引 Python 运行时；需要能力就写成 Rust 工具（现 14 个） |
| 远程目标 | 属于业务数据不是全局配置；M2 建 `remote_targets` 表后在会话总览的 SSH / RDP 页签维护，连接跳 `/remote` |
| 日志级别 | 只认 `RUST_LOG` 环境变量（`core/src/logging/config.rs:122`），改了要重启；页上只读回显 |
| 审计开关 | 审计 = `tracing` 日志，没有第二套落盘，也没有可关的开关 |

工时：页签壳 + 技能编辑器 + MCP 表单 + 关于诊断搬迁约 **+1 人天**，并入 M1.6（M1.6 合计 +3）；新增后端是一个 `SkillStore`（约 220 行）+ 四个技能命令 + 一个 `McpHub`（约 600 行）+ 四个 MCP 命令，全部在 `lib.rs:300` 的 `generate_handler!` 注册。

顺序：M1.5 先删 profile（`SystemInfo.tsx` 缩到约 110–130 行），M1.6 再把 `Settings.tsx` + `SystemInfo.tsx` 合成 `pages/settings/` 五页签；两个文件各只动一次，侧栏「系统信息 → 系统设置」与页签同批落名（§12.6）。远程目标不另设页面，统一在会话总览的 SSH / RDP 页签增删改与连接。

### 12.12 变更记录

- 2026-11-25：远程控制并入会话总览。侧栏收为 6 项；会话总览页签扩为 `全部会话 / Windows / Linux / SSH / RDP` 并带计数；删除「监听器（全部）/ 权限（全部）」两个下拉与 `Ctrl+K`；SSH / RDP 页签内可新建 / 编辑 / 删除 / 刷新 / 连接，点「连接」写 `remoteView` 后跳 `/remote` 的终端视图。`/remote` 降为深链，不再占侧栏。