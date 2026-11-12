# SmartLink v2 完整重构计划 · PLAN-V2-COMPLETE

> 2026-11-12 立。本文件是 v2 单进程精简版的**唯一开工依据**。
> 配套架构图见 `docs/refactor/ARCH-V2-RUSTDESK.md`；v1 方案 `PLAN-SINGLE-PROCESS.md` 已作废，仅留档。
> 决策已经在多轮对话中拍板，本计划不再讨论「要不要砍」，只写「怎么搬、搬完验收什么、哪天交付」。

---

## 0. 一页摘要

| 项 | 内容 |
|---|---|
| **目标** | 把 teamserver（`red-cell` 独立进程）与 master（Tauri UI）合并为**单二进制 `SmartLink.exe`**；对标 RustDesk 的单进程、内存通道、事件驱动范式；保留 C2 特性（Demon 协议 / listener / payload 构建 / socket pivot / job 队列）；AI 副驾驶全留并加强 |
| **砍** | REST 30+ 路由、operator WebSocket、auth/RBAC/rate_limiter（单用户）、PyO3 插件（-30 MB）、`client-cli` 独立 CLI、`client/` egui 旧 GUI、`webhook/`、`mcp_stdio.rs` 子进程桥、`metrics.rs`、`corpus_capture.rs`、loopback HTTP 通道 |
| **留** | Demon 二进制协议（`agent/demon/` FROZEN）、Archon/Phantom/Specter 三个 agent、AI 整树（~20k 行）、screen UDP 通道、ListenerManager、PayloadBuilderService、SocketRelayManager、Job 队列 |
| **新结构** | 3 个业务 crate：`smartlink-core`（L2+L3+L4）/ `smartlink-edge`（L1）/ `master`（L5 Tauri），加 `ai-core` 与 `common` 不动 |
| **单二进制** | `master/src-tauri/` 启动时 `Core::boot(profile)` 起 core 与 edge，UI 与核心同进程；只暴露 agent 回连端口（443/80/53），不开内部 REST/WS 端口 |
| **工期** | **15–19 工作日**（单人全职），分 P0–P8 共 9 个阶段；每个阶段必须 `cargo check -p <crate>` 通过 + 对应单测通过才进下一步 |
| **体积目标** | `SmartLink.exe` bundle ≤ 80 MB（PyO3 砍掉后预计 50–60 MB） |

---

## 1. 背景与决策

### 1.1 为什么合并

1. **原 v1 方案不够精简**：v1 是「teamserver 保持独立进程，master 通过 REST + WS 调用」，本质是把 egui 换成 Tauri，跨进程通道原封不动。这带来三个问题：
   - agent checkin 到前端渲染要走 HTTP loopback + WS 序列化，延迟 5–20 ms；
   - AI token 流式输出要走 SSE 绕一圈，前端 EventSource 自己拼流；
   - 部署要起两个进程、两个端口、两份日志，单用户场景下完全是负担。
2. **对标 RustDesk**：RustDesk 客户端是单二进制，UI 与核心同进程，模块间走 `tokio::sync` 通道，事件总线一个 `broadcast::Sender` 扇出。这套范式已经被证明在桌面远程控制场景下简洁高效，SmartLink v2 直接照搬。
3. **单用户**：不再考虑多人协作、RBAC、operator 切换、审计 webhook，这些是为团队作战设计的，单用户场景下都是死代码。

### 1.2 非目标（明确不做）

- **不做**：多人 operator、RBAC 权限矩阵、外部 webhook 推送、Prometheus metrics、Python 插件生态。
- **不做**：agent 协议改造（Demon 0xDEADBEEF / AES-256-CTR / ECDH 一字不改，Archon/Phantom/Specter 照连）。
- **不做**：UI 框架更换（Tauri 2 + React/TS 已在 master 里，继续用）。
- **不做**：数据库迁移（SQLite schema 不动，只换连接方式）。

### 1.3 决策清单（已拍板，不可动摇）

| 编号 | 决策 | 理由 |
|---|---|---|
| D1 | 单进程，teamserver + master = `SmartLink.exe` | 砍跨进程通信，砍端口，砍部署复杂度 |
| D2 | 单机单用户，砍登录页 / operator 切换 / RBAC / rate limiter / audit webhook | 不为不存在的用户群设计权限 |
| D3 | PyO3 / Python 插件砍掉 | -30 MB 体积，agent 执行 py 脚本走 BOF / 进程 exec，不走插件 |
| D4 | `client-cli` 独立 CLI 砍掉 | AI 副驾驶内置在 master，不需要第二个入口 |
| D5 | AI 全留并加强 | run / memory / agent_loop / knowledge / skill / confirm / provider / tools / kb 整树搬；tool 直接调 `Arc<Core>`，不再走 loopback HTTP |
| D6 | 五层分层：L5 UI / L4 Services / L3 Domain / L2 Infra / L1 Edge，依赖只能向下 | 防止 core 重新变成大泥球 |
| D7 | 3 个业务 crate：`smartlink-core` / `smartlink-edge` / `master` | 边界清晰，编译隔离 |
| D8 | 对标 RustDesk：单 `Arc<Core>` 状态容器、EventBus 唯一 fan-out、内部零 HTTP | 内存通道替代跨进程通道 |
| D9 | agent 协议、listener、payload 构建、socket pivot、job 队列保留 | 这是 C2 的核心价值，不能砍 |

---

## 2. 架构概要

### 2.1 五层依赖（铁律）

```
L5  UI Bridge    master/src-tauri/          Tauri command ─► core.method()；events.rs ◄─ EventBus
L4  Services     core/src/services/         agent_ops / listener_ops / payload_ops / ai_ops
L3  Domain       core/src/domain/           AgentRegistry / ListenerManager / JobQueue / AiRuntime / ...
L2  Infrastructure core/src/infra/          Database / EventBus / Shutdown / Logging / WriteQueue
L1  Edge         smartlink-edge/            Axum agent HTTP callback / Demon parser / UDP screen
```

**依赖方向**：L5 可调 L4/L3/L2/L1；L4 可调 L3/L2；L3 只能调 L2；L2 只依赖标准库 + sqlx + tokio；L1 可调 L2/L3，**不能**调 L5。

### 2.2 Crate 布局

```
smart1.0/
├── ai-core/                 # 不动：纯 AI 原语（context 压缩 / budget / loop guard）
├── common/                  # 不动：Profile / OperatorMessage 等共享类型
├── core/                    # = smartlink-core，L2+L3+L4
│   └── src/
│       ├── lib.rs           # pub struct Core { ... }  ← 唯一状态容器
│       ├── infra/            # 从 teamserver/src/database/ + events.rs + shutdown.rs 搬
│       ├── domain/          # 从 agents/ + agent_liveness/ + listeners/ + dispatch/ + payload_builder/ + sockets/ 搬
│       ├── services/        # 新写薄壳：把 domain 方法包装成 Tauri command 友好的 async fn
│       └── ai/              # 整树搬入（run/memory/knowledge/skill/provider/tools/kb）
├── edge/                    # 新 crate：L1，替代 agent-callback/
│   └── src/
│       ├── lib.rs           # pub async fn run_agent_listener(core: Arc<Core>, port: u16)
│       ├── http.rs          # Axum router，仅 /havoc + external listener 路径
│       ├── demon.rs         # 从 teamserver/src/demon/ 搬（parser + init + ack）
│       └── udp_screen.rs    # screen_udp 独立 task
├── master/src-tauri/        # L5
│   └── src/
│       ├── lib.rs           # Tauri Builder + setup(Arc<Core>) + 起 edge task
│       ├── commands/        # 薄壳，每个 command 一行 core.xxx()
│       ├── events.rs        # EventBus subscribe → app.emit 桥
│       └── ai_events.rs     # AiRuntime broadcast → app.emit("ai:token")
└── teamserver/              # P2 完成后整个目录删除
```

### 2.3 Core 状态容器（唯一 `Arc<Core>`）

```rust
// core/src/lib.rs（目标形态，P4 完成后长这样）
pub struct Core {
    // L2 infrastructure
    pub db: Database,
    pub bus: EventBus,
    pub shutdown: ShutdownController,

    // L3 domain
    pub agents: AgentRegistry,
    pub listeners: ListenerManager,
    pub jobs: CommandDispatcher,
    pub payloads: PayloadBuilderService,
    pub pivots: SocketRelayManager,
    pub screen: ScreenManager,

    // AI runtime（状态挂这里，方便 Tauri command 直调）
    pub ai: AiRuntime,
}

impl Core {
    /// 单进程入口：从 profile 起一个完整 Core。
    pub async fn boot(profile_path: &Path) -> Result<Arc<Self>, CoreError> { /* ... */ }
}
```

**为什么不要 FromRef**：RustDesk 风格，Tauri command 直接 `tauri::State<Arc<Core>>`，取字段就是 `core.agents.list(...)`，没有 20 个 FromRef impl。

### 2.4 事件流对比

**旧**：agent 回连 → teamserver HTTP /havoc → AgentRegistry 更新 → EventBus → OperatorConnectionManager 推 WS → master WebSocket → 前端 setState。延迟 5–20 ms。

**v2**：agent 回连 → edge::http handler → `core.agents.checkin(...)` → `core.bus.broadcast(DomainEvent::AgentCheckin{..})` → master/events.rs 订阅分支 → `app.emit("agent:checkin", payload)` → 前端 addEventListener。延迟 0.1–0.5 ms。

**AI token 同理**：旧设计走 SSE 绕一圈，v2 走 `broadcast::Sender<AiTokenEvent>` 直推。

---

## 3. 文件搬迁映射表

> 行数基于 2026-11-12 实测。每搬一个文件跑 `cargo check -p smartlink-core`（或 `-p smartlink-edge`），通过才进下一个。

### 3.1 L2 Infrastructure（core/src/infra/）

| 源（teamserver/src/） | 目标（core/src/infra/） | 行数 | 备注 |
|---|---|---|---|
| database/mod.rs | infra/db/mod.rs | 351 | 改 `pub use`；删 operators.rs 相关 |
| database/error.rs | infra/db/error.rs | 148 | 直搬 |
| database/audit.rs | infra/db/audit.rs | 449 | 砍 webhook 调用，只留 SQLite 表 |
| database/audit_pruner.rs | infra/db/audit_pruner.rs | 191 | 直搬 |
| database/agent_groups.rs | infra/db/agent_groups.rs | 325 | 直搬 |
| database/backup.rs | infra/db/backup.rs | 236 | 直搬 |
| database/crypto.rs | infra/db/crypto.rs | 174 | 直搬 |
| database/ecdh.rs | infra/db/ecdh.rs | 673 | 直搬（Demon ECDH 落库） |
| database/health.rs | infra/db/health.rs | 545 | 直搬 |
| database/links.rs | infra/db/links.rs | 243 | 直搬 |
| database/listener_access.rs | infra/db/listener_access.rs | 132 | 直搬 |
| database/listeners.rs | infra/db/listeners.rs | 313 | 直搬 |
| database/loot.rs | infra/db/loot.rs | 438 | 直搬 |
| database/operators.rs | **删除** | 233 | 单用户不需要 operator 表 |
| database/transfers.rs | infra/db/transfers.rs | 418 | 直搬 |
| database/write_queue.rs | infra/db/write_queue.rs | 278 | 直搬 |
| events.rs | infra/bus.rs | 17,532 | **拆分**：EventBus 本体留下，OperatorConnectionManager 删 |
| shutdown.rs | infra/shutdown.rs | 14,926 | 直搬 |
| logging/ | infra/logging/ | 1,084 | 整树搬 |
| **小计** | | **~45k** | 其中 events.rs 要拆分砍一半 |

### 3.2 L3 Domain（core/src/domain/）

| 源 | 目标 | 行数 | 备注 |
|---|---|---|---|
| agents/（20 文件） | domain/agent/ | 5,784 | AgentRegistry + AgentLiveness 合并 |
| agent_liveness/（5 文件） | domain/agent/liveness.rs | 1,075 | 并入上面 |
| listeners/（48 文件） | domain/listener/ | 15,111 | 砍 external bridge（转 webhook/REST 那一段） |
| dispatch/（103 文件） | domain/job/ | 28,971 | CommandDispatcher + JobQueue |
| payload_builder/（44 文件） | domain/payload/ | 10,526 | 保留 mingw-w64 / nasm 调用 |
| sockets/（22 文件） | domain/pivot/ | 2,786 | SocketRelayManager 整树 |
| screen_stream.rs | domain/screen/stream.rs | 24,973 | 直搬 |
| screen_udp.rs | domain/screen/udp.rs | 42,071 | 直搬 |
| image_format.rs | domain/screen/image_format.rs | 3,010 | 直搬 |
| normalize.rs | domain/normalize.rs | 7,006 | 直搬 |
| preflight.rs | domain/preflight.rs | 11,599 | 直搬 |
| agent_events.rs | domain/agent/events.rs | 25,298 | 直搬 |
| **小计** | | **~178k** | 大头是 dispatch 和 screen_udp |

### 3.3 AI 整树（core/src/ai/）

| 源 | 目标 | 行数 | 备注 |
|---|---|---|---|
| ai/mod.rs | ai/mod.rs | 254 | 改 `pub use` |
| ai/run.rs | ai/run.rs | 3,559 | **AiRuntime 核心，P5 最后搬** |
| ai/memory.rs | ai/memory.rs | 1,960 | 直搬 |
| ai/agent_loop.rs | ai/agent_loop.rs | 820 | 直搬 |
| ai/knowledge.rs | ai/knowledge.rs | 876 | 直搬 |
| ai/skill.rs | ai/skill.rs | 693 | 直搬 |
| ai/confirm.rs | ai/confirm.rs | 594 | 直搬 |
| ai/run_store.rs | ai/run_store.rs | 933 | 直搬 |
| ai/chat_store.rs | ai/chat_store.rs | 281 | 直搬 |
| ai/types.rs | ai/types.rs | 270 | 直搬 |
| ai/state_machine.rs | ai/state_machine.rs | 219 | 直搬 |
| ai/context_bridge.rs | ai/context_bridge.rs | 211 | 直搬 |
| ai/results.rs | ai/results.rs | 194 | 直搬 |
| ai/session.rs | ai/session.rs | 73 | 直搬 |
| ai/stop_reason.rs | ai/stop_reason.rs | 101 | 直搬 |
| ai/kb/（11 文件） | ai/kb/ | 6,410 | 整树搬 |
| ai/provider/（6 文件） | ai/provider/ | 1,763 | 整树搬 |
| ai/tools/（10 文件） | ai/tools/ | 4,521 | **重点改造**：tool 直接调 `Arc<Core>`，不再走 loopback HTTP |
| **小计** | | **~23k** | 全留，tools/ 是改造重点 |

### 3.4 L1 Edge（smartlink-edge/）

| 源 | 目标 | 行数 | 备注 |
|---|---|---|---|
| demon/（11 文件） | edge/src/demon/ | 3,667 | parser + init + ack |
| api/ 里 /havoc router 部分 | edge/src/http.rs | ~2,000 | 从 api/ 摘出来，只留 agent callback |
| **新建** edge/src/lib.rs | | ~200 | `run_agent_listener(core, port)` |
| **新建** edge/src/udp_screen.rs | | ~100 | 起 screen_udp task |
| **小计** | | **~6k** | 其余 api/ 全删 |

### 3.5 删除清单（不搬，直接删）

| 路径 | 行数 | 理由 |
|---|---|---|
| teamserver/src/api/（50 文件） | 20,839 | REST 全砍 |
| teamserver/src/websocket/（27 文件） | 8,594 | operator WS 全砍 |
| teamserver/src/auth/（8 文件） | 2,700 | 单用户无登录 |
| teamserver/src/rbac/（5 文件） | 1,078 | 单用户无权限矩阵 |
| teamserver/src/service/（13 文件） | 2,750 | REST 桥接层 |
| teamserver/src/mcp/（3 文件） | 886 | 外部 MCP 桥，内置到 ai/tools/ |
| teamserver/src/mcp_stdio.rs | 4,756 | 子进程桥砍 |
| teamserver/src/plugins/（10 文件） | 4,460 | PyO3 砍 |
| teamserver/src/webhook/（7 文件） | 1,769 | 外部通知桥砍 |
| teamserver/src/metrics.rs | 8,965 | Prometheus 砍 |
| teamserver/src/rate_limiter.rs | 10,327 | 单用户不需要 |
| teamserver/src/session_ws.rs | 4,687 | session WS 砍 |
| teamserver/src/corpus_capture.rs | 13,366 | 测试专用 |
| client/（egui 旧 GUI） | 估 ~50k | 已被 master 替代 |
| client-cli/（AI CLI） | 估 ~8k | 砍，AI 内置 master |
| **小计删除** | **~145k** | 接近 teamserver 总量的一半 |

---

## 4. 阶段拆解（P0–P8）

> 每阶段工时按单人全职估。**验收标准**是硬门：不通过不进下一步。

### P0 · 文档与骨架（已完成）

- 工时：0.5 d（已花）
- 已完成：
  - `core/Cargo.toml` + `core/src/lib.rs` 骨架（commit `a20de52`）
  - `docs/refactor/ARCH-V2-RUSTDESK.md`（237 行）
  - 本文件 `PLAN-V2-COMPLETE.md`
  - workspace `Cargo.toml` members 已加 `core`
- 验收：
  - `cargo check -p smartlink-core` 通过
  - 文档在 `docs/refactor/` 落盘并推 main

### P1 · 立 core crate，搬 L2 Infra（4–5 d）

- **P1a**：搬 `database/`（16 文件，~4.7k 行）到 `core/src/infra/db/`
  - 每搬一个文件跑 `cargo check -p smartlink-core`
  - 修 import：`red_cell::` → `smartlink_core::`
  - `core/Cargo.toml` 补 sqlx（sqlite）、tokio、time、tracing-appender、tracing-subscriber
  - 删 `database/operators.rs`
- **P1b**：搬 `events.rs` 的 EventBus 本体到 `infra/bus.rs`（拆分：留 EventBus + DomainEvent 枚举，删 OperatorConnectionManager）
- **P1c**：搬 `shutdown.rs`、`logging/` 到 `infra/`
- 验收：
  - `cargo check -p smartlink-core` 通过
  - `cargo test -p smartlink-core --lib -- --test-threads=1` 通过（database 单测跑过）
  - 旧 `teamserver` 仍能编译通过（core 与 teamserver 并存，未删）

### P2 · 砍 REST / auth / WS / PyO3（2–3 d）

- **P2a**：从 `teamserver/src/api/` 摘出 `/havoc` router（agent callback）到 `edge/src/http.rs`，其余 api/ 文件删除
- **P2b**：删 `websocket/`、`auth/`、`rbac/`、`service/`、`webhook/`、`mcp/`、`mcp_stdio.rs`、`plugins/`、`metrics.rs`、`rate_limiter.rs`、`session_ws.rs`、`corpus_capture.rs`
- **P2c**：删 `client/`、`client-cli/` 目录；workspace members 移除
- **P2d**：`teamserver/src/main.rs` 简化到只起 agent HTTP callback（临时形态，P3 后 edge crate 接管）
- 验收：
  - `cargo check -p red-cell` 通过
  - agent 能回连 `teamserver`（用 Archon 测试 payload）
  - 启动日志无 auth / websocket / pyo3 相关初始化

### P3 · edge crate（1–2 d）

- **P3a**：立 `edge/` crate（Cargo.toml + lib.rs）
- **P3b**：搬 `demon/` 到 `edge/src/demon/`
- **P3c**：把 P2a 摘出的 `/havoc` router 移到 `edge/src/http.rs`，调 `Arc<Core>` 方法
- **P3d**：起 `screen_udp` task（从 `core/src/domain/screen/udp.rs` 起一个独立 tokio task）
- 验收：
  - `cargo check -p smartlink-edge` 通过
  - `cargo test -p smartlink-edge --lib -- --test-threads=1` 通过
  - Archon payload 回连 edge 端口成功，agent checkin 事件能被 EventBus 收到

### P4 · Tauri commands 桥（2–3 d）

- **P4a**：`master/src-tauri/src/lib.rs` 改 setup：`Core::boot(profile)` 起 core，作为 `tauri::State<Arc<Core>>` 注入
- **P4b**：新建 `commands/agent.rs`、`commands/listener.rs`、`commands/payload.rs`、`commands/system.rs`，每个 command 一行 `core.xxx().await`
- **P4c**：删 `master/src-tauri/src/api.rs`（55 KB reqwest 代理层，全删）
- **P4d**：前端 React 层改 Tauri invoke 路径（原来调 `fetch("http://localhost:50000/api/...")`，改为 `invoke("agent_list")`）
- 验收：
  - `cargo check -p red-cell-client` 通过
  - 前端「sessions 列表」页能列出 Archon agent
  - 前端「listener 创建」能调通 core 方法
  - 启动后 `netstat -ano` 看不到 50000 / 40056 端口

### P5 · AI 整树搬入（3–4 d）

- **P5a**：搬 AI 非 tools/ 部分（run/memory/knowledge/skill/confirm/provider/kb/）到 `core/src/ai/`
  - `ai/run.rs` 是大头（3,559 行），注意拆 AiRuntime 为 Tokio task
  - AiRuntime 内部 `broadcast::Sender<AiTokenEvent>`，不再走 SSE
- **P5b**：改造 `ai/tools/`：tool 直接持有 `Arc<Core>`，调 `core.agents.exec(...)` / `core.listeners.list(...)`，不再发 loopback HTTP
  - `tools/mod.rs`（929 行）是入口，重点改
- **P5c**：`master/src-tauri/src/ai_events.rs` 新建：订阅 `AiTokenEvent` broadcast → `app.emit("ai:token", chunk)`
- **P5d**：前端 AI 聊天窗改 `listen("ai:token", ...)` 流式渲染
- 验收：
  - `cargo check -p smartlink-core` 通过
  - AI 聊天能跑通：输入问题 → token 流式输出到前端
  - AI tool 调 `agent_exec` 能真实在 Archon agent 上执行命令

### P6 · EventBus → tauri::emit（1–2 d）

- **P6a**：`master/src-tauri/src/events.rs` 新建：订阅 EventBus 的 `DomainEvent` 枚举，按 variant 分发到 `app.emit("agent:checkin", ...)` / `app.emit("listener:created", ...)` 等
- **P6b**：前端 React 层改 `listen("agent:checkin", ...)` 代替 WebSocket onmessage
- **P6c**：删 `master/src-tauri/src/screen_ws.rs`（如果存在），screen 流改走 UDP 直出
- 验收：
  - agent checkin 到前端列表渲染延迟 < 1 ms（用日志时间戳对比）
  - 前端无 WebSocket 连接代码残留

### P7 · E2E + bundle（2–3 d）

- **P7a**：`automatic-test/test.py` 改造：原来测 `red-cell-cli → teamserver HTTP → agent`，改为测 `SmartLink.exe → edge → agent`
- **P7b**：手动测试清单（`docs/test-plan.md` 更新）：
  - 启动 SmartLink.exe，Archon payload 回连
  - 创建 HTTP listener，Archon 连上来
  - AI 聊天跑通，tool 调 agent_exec
  - 屏幕截图拉流（UDP 通道）
  - payload 构建（mingw-w64 + nasm）
- **P7c**：Tauri bundle 打包，测体积 ≤ 80 MB
- 验收：
  - E2E 测试全绿
  - bundle 体积达标
  - 启动 SmartLink.exe 一个进程搞定，无 teamserver 独立进程

### P8 · 分层重构收尾（2–3 d）

- **P8a**：检查 core/src/ 里是否有「L3 调 L4」或「L4 调 L5」的反向依赖，修掉
- **P8b**：`services/` 层薄壳补齐（如果 P4 直接调 domain 跳过了 services）
- **P8c**：`teamserver/` 目录最后删除，workspace members 移除
- 验收：
  - `cargo check --workspace` 通过（只剩 ai-core / common / core / edge / master）
  - 分层依赖方向无反向（用 `cargo tree` 或手动 audit）

---

## 5. 依赖图

```
P0 (文档+骨架) ─┬─► P1 (搬 L2 Infra) ──► P2 (砍 REST/auth/ws) ──► P3 (edge crate)
                │                                                      │
                │                                                      ▼
                │                                              P4 (Tauri commands)
                │                                                      │
                │                                                      ▼
                └──► P5 (AI 整树) ──────────────────────────────► P6 (EventBus→emit)
                                                                       │
                                                                       ▼
                                                                  P7 (E2E + bundle)
                                                                       │
                                                                       ▼
                                                                  P8 (分层收尾)
```

**关键路径**：P0 → P1 → P2 → P3 → P4 → P6 → P7 → P8（AI 的 P5 可以与 P3/P4 并行，但 P5b 改造 tool 依赖 P4 的 `Arc<Core>` 已注入）。

---

## 6. 风险登记

| ID | 风险 | 概率 | 影响 | 缓解 |
|---|---|---|---|---|
| R1 | `events.rs`（17.5k 行）拆分时漏搬 EventBus 方法 | 中 | 高 | 拆分前先 `cargo test -p red-cell` 拿基线；拆完跑同样测试 |
| R2 | `dispatch/`（29k 行）整体搬入 domain/job/ 时 import 风暴 | 高 | 中 | 分批搬：先 mod.rs + dispatcher.rs，再搬子命令；每批 check 通过 |
| R3 | AI `tools/` 改 `Arc<Core>` 后循环依赖（core → ai → core） | 中 | 高 | AI tool 定义在 `core/src/ai/tools/`，持有 `Arc<Core>`；Core 字段 `ai: AiRuntime` 在 `Core::boot` 末尾注入 tool 的 core 引用（用 `Arc::downgrade` 或延迟 set） |
| R4 | Tauri bundle 体积超 80 MB | 中 | 中 | PyO3 砍掉后已省 30 MB；再检查 `payload_builder` 是否打包了 mingw-w64（不打包，运行时系统 PATH 找） |
| R5 | `screen_udp` 在 Windows 走 named pipe / UDP loopback 不稳 | 低 | 中 | P3d 先在本机 Archon 回连测一次；不稳就退回 TCP loopback 但不暴露端口 |
| R6 | 前端 React 层改动量大（所有 fetch 改 invoke） | 高 | 中 | P4d 分批改页面：先 sessions / listeners，再 AI 聊天，最后 screen |
| R7 | 删 teamserver/ 后旧 E2E 测试全挂 | 高 | 低 | P7a 一次性改 `automatic-test/test.py`，旧测试归档到 `automatic-test/legacy/` |
| R8 | SQLite 数据库文件在 core 与旧 teamserver 间 schema 漂移 | 低 | 中 | 数据库 schema 不动（不搬表结构），只换连接方式；旧 .db 文件直接复用 |

---

## 7. 回滚策略

1. **git tag**：P0 完成后打 `v1-stable` tag（当前 main HEAD `a20de52`），随时可以 `git checkout v1-stable` 回到 teamserver + master 分离状态。
2. **v1 保留**：`teamserver/` 目录在 P8 之前不删，P2 只是砍 api/auth/ws，P8 才删整目录。
3. **每个 P 阶段打 tag**：`v2-p1`、`v2-p2`、...、`v2-p7`，出问题回退到上一个 tag。
4. **数据库不迁移**：SQLite .db 文件原地复用，不存在「v2 升级失败丢数据」的回滚问题。
5. **agent payload 不重编**：Demon/Archon/Phantom/Specter 二进制协议不变，v1 编的 payload 在 v2 上照样能回连。

---

## 8. 测试策略

### 8.1 每层测试

| 层 | 测试类型 | 工具 | 覆盖率目标 |
|---|---|---|---|
| L2 Infra | 单测（database CRUD / EventBus 扇出） | `cargo test -p smartlink-core` | ≥ 70% |
| L3 Domain | 单测 + 集成（AgentRegistry 注册 / ListenerManager 生命周期） | `cargo test -p smartlink-core` | ≥ 60% |
| L4 Services | 集成（core.method() 端到端） | `cargo test -p smartlink-core` | ≥ 50% |
| L1 Edge | 集成（Archon payload 回连） | `cargo test -p smartlink-edge` + 手动 | ≥ 60% |
| L5 UI | 前端组件测试 + E2E | Vitest + Playwright（可选） | 关键页面 100% |

### 8.2 E2E 流程（P7 验收）

```
1. 启动 SmartLink.exe（一个进程）
2. 编 Archon payload，指向 SmartLink.exe 的 edge 端口
3. 运行 payload，agent 回连
4. 前端 sessions 页看到 agent，< 100 ms
5. 前端创建 HTTP listener
6. AI 聊天输入「在 agent xxx 上执行 whoami」
7. AI tool 调 core.agents.exec(xxx, "whoami")
8. 前端 AI 窗口流式输出 token，最终显示命令输出
9. 前端拉屏幕截图（UDP 通道）
10. 关闭 SmartLink.exe，所有 tokio task 优雅退出
```

### 8.3 Windows 测试注意

- 所有 `cargo test` 必须加 `-- --test-threads=1`（并行会耗尽测试线程，报 os error 193 假失败）。
- 禁止 `cargo check --workspace`（会编译 Linux-only phantom 必失败），用 `cargo check -p <crate>`。

---

## 9. 验收标准

### 9.1 功能

- [ ] SmartLink.exe 单进程启动，netstat 只看到 agent 回连端口（443/80/53），无 50000 / 40056
- [ ] Archon payload 回连成功，agent checkin 事件 100 ms 内到前端
- [ ] HTTP / DNS / SMB listener 创建 / 启动 / 停止全通
- [ ] Payload 构建（mingw-w64 + nasm 交叉编译 Archon）成功
- [ ] AI 聊天跑通，token 流式输出到前端
- [ ] AI tool 调 agent_exec 在真实 agent 上执行命令
- [ ] 屏幕截图 UDP 通道拉流成功（30 fps）
- [ ] Socket pivot（SOCKS 代理）通

### 9.2 体积

- [ ] `SmartLink.exe` Tauri bundle ≤ 80 MB（解压后）
- [ ] 启动内存 ≤ 200 MB（旧 teamserver + master 分离约 350 MB）

### 9.3 代码

- [ ] 无 `client/`、`client-cli/`、`teamserver/api/`、`teamserver/auth/`、`teamserver/websocket/`、`teamserver/plugins/` 残留
- [ ] 无 loopback HTTP 调用（grep `reqwest` 只在 edge 的 outbound 调用出现）
- [ ] 无 FromRef impl（core 直接 `tauri::State<Arc<Core>>`）
- [ ] 注释 ≥ 30% 中文，无魔数，无 `unwrap()`/`expect()`（非测试）
- [ ] `cargo clippy --workspace` 无 warning

### 9.4 文档

- [ ] `docs/refactor/PLAN-V2-COMPLETE.md`（本文件）落盘
- [ ] `docs/refactor/ARCH-V2-RUSTDESK.md` 落盘
- [ ] `docs/setup.md` 更新为单进程启动步骤
- [ ] `docs/test-plan.md` 更新为 v2 E2E 流程

---

## 10. 工期汇总表

| 阶段 | 工时（工作日） | 累计 | 依赖 |
|---|---|---|---|
| P0 文档与骨架 | 0.5 | 0.5 | — |
| P1 搬 L2 Infra | 4–5 | 4.5–5.5 | P0 |
| P2 砍 REST/auth/ws/pyo3 | 2–3 | 6.5–8.5 | P1 |
| P3 edge crate | 1–2 | 7.5–10.5 | P2 |
| P4 Tauri commands 桥 | 2–3 | 9.5–13.5 | P3 |
| P5 AI 整树搬入 | 3–4 | 12.5–17.5 | P4（可与 P3 并行） |
| P6 EventBus→emit | 1–2 | 13.5–19.5 | P4 |
| P7 E2E + bundle | 2–3 | 15.5–22.5 | P5, P6 |
| P8 分层收尾 | 2–3 | 17.5–25.5 | P7 |
| **合计** | **17.5–25.5 d** | | |

> 单人全职按 22 工作日/月估，**约 1 个月**交付 v2.0。
> 如果 P5 与 P3/P4 并行，压缩到 **15–19 工作日**（约 3 周）。

---

## 11. 下一会话开工点

**P1a：搬 `teamserver/src/database/` 到 `core/src/infra/db/`**。

具体步骤：

1. `core/Cargo.toml` 补依赖：
   ```toml
   sqlx = { version = "0.8", features = ["sqlite", "runtime-tokio", "chrono", "uuid"] }
   tokio = { workspace = true }
   chrono = { workspace = true }
   uuid = { workspace = true }
   tracing-appender = "0.2"
   tracing-subscriber = { version = "0.3", features = ["env-filter"] }
   ```
2. 建 `core/src/infra/mod.rs`、`core/src/infra/db/mod.rs`
3. 一个一个搬 `database/*.rs`，每搬一个：
   - 改 `use red_cell::...` → `use smartlink_core::...`
   - `cargo check -p smartlink-core`
4. 删 `database/operators.rs`（单用户不需要）
5. 跑 `cargo test -p smartlink-core --lib -- --test-threads=1`
6. 完成后打 tag `v2-p1`，commit + push

**Beads 任务**：`red-cell-c2-ja2nq`（P1 立 core crate）状态从 in_progress 推进到 closed，开始 `red-cell-c2-gwd7l`（P2 砍 REST/auth/ws）。

---

**本计划到此结束。下一会话直接从 P1a 开始搬 database/，不再讨论架构。**
