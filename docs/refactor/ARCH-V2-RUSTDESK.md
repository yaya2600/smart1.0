# SmartLink v2 架构 · 单进程单用户 · 对标 RustDesk

> 2026-11-12 立，v2 定稿。与 `docs/refactor/PLAN-V2-COMPLETE.md`（v1.4）配套：
> PLAN 管「删什么、按什么顺序删、删多少」，本文管「装成什么样、谁调谁、数据怎么流」。
> 本文替代已删除的 v1 方案架构章节——v1 只是把 REST 端点 1:1 翻成 Tauri command，跨进程、跨端口、鉴权链一样没动，不是真精简。

---

## 0. 三条不变量

| 编号 | 不变量 | 判定方法 |
|---|---|---|
| I1 | **一个进程、一个二进制**：`SmartLink.exe` = Tauri WebView + `smartlink-core` + `smartlink-edge`，同进程、同地址空间、同一 Tokio runtime | 任务管理器只出现一个进程；`netstat` 只看到 agent 回连口 |
| I2 | **内部零 HTTP、零 WebSocket**：Tauri command 直接调 `Arc<Core>` 方法；前端只收 `tauri::emit` 事件 | 代码里 `reqwest` / `localhost` / `ws://` 零命中 |
| I3 | **单机单用户**：无登录页、无 operator 切换、无 RBAC、无团队审计、无限流 | 前端路由表里没有 `/login`；`auth/`、`rbac/` 目录不存在 |

违反任一条的改动必须回到 PLAN 开决策条目，不允许在实现阶段私自加回来。

---

## 1. 对标 RustDesk 的取舍

RustDesk 客户端的关键特征，v2 直接照搬：

| RustDesk 做法 | SmartLink v2 对应 | 被替换掉的旧东西 |
|---|---|---|
| 单二进制，UI 与核心同进程 | `SmartLink.exe` = Tauri + core + edge 同进程 | teamserver 独立进程 + master 远程 REST |
| 内部零 HTTP，模块间走内存通道 | Tauri command 直接调 `Arc<Core>` 方法 | `api/` 30+ REST 路由、`service/` 桥接层 |
| 事件总线 = `broadcast::Sender`，UI 订阅 | 一个 `EventBus`，Tauri 订阅后 `app.emit` | operator WebSocket、audit webhook、session WS |
| 状态 = `Arc<...>` 单容器 | 一个 `Core` struct，子系统挂字段 | `FromRef` 样板、`TeamserverState` 20+ 字段 |
| 媒体通道独立 UDP lane + FEC | 屏幕 UDP 通道保留，独立 Tokio task | `master/src-tauri/src/screen_ws.rs` WSS 代理层 |
| 外部端口只在 peer 之间 | `edge` 只绑 agent 回连端口 | 内部 loopback REST 端口 + WS 端口 |

**必须保留的 C2 特征**（RustDesk 没有，但单用户 C2 不能砍）：

- Demon 二进制协议：`0xDEADBEEF` magic / AES-256-CTR / ECDH 握手 / 单调 CTR，**一个字节都不改**。
- `ListenerManager`：只保留 HTTP（用户自备证书时启用 HTTPS）。DNS(53) / SMB(named pipe) / external 转发全砍。
- `PayloadBuilder`：`mingw-w64` + `nasm` 交叉编译 Demon / Archon；Phantom / Specter 走 cargo。
- `SocketRelayManager`：pivot / socks 代理，agent 侧 socket 转发。
- Job 队列：agent 回连拉取任务，任务结果回写 SQLite。
- 多 agent 注册与生命周期（单用户不等于单 agent）。

---

## 2. 五层架构（依赖只允许向下）

```
┌───────────────────────────────────────────────────────────────────┐
│ L4 界面        master/ + master/src-tauri/                        │
│    Tauri command ──► edge / core 方法      （直接 Rust 调用）      │
│    app.emit      ◄── EventBus.subscribe() （broadcast 订阅）       │
├───────────────────────────────────────────────────────────────────┤
│ L3 传输        edge/                                              │
│    HTTP(S) listener / Demon 编解码 / ECDH 握手 / UDP 帧通道        │
│    只做协议翻译：外部字节 ↔ Core 调用，不做业务判定                │
├───────────────────────────────────────────────────────────────────┤
│ L2 C2 业务     core/src/{ai,agents,dispatch,payload_builder,       │
│                sockets,screen,kb,jobs,audit}                      │
│    AI 编排 / 登记 / 任务队列 / 命令分发 / 构建 / 投屏 / 知识库      │
├───────────────────────────────────────────────────────────────────┤
│ L1 基础设施    core/src/{database,logging,config,events,crypto}    │
│    SQLite(WAL) / 日志 / 配置 / 事件总线 / 密钥                     │
├───────────────────────────────────────────────────────────────────┤
│ L0 基础        common/ + ai-core/                                  │
│    协议常量 / 领域模型 / 加密原语 / provider 抽象（无 IO）          │
└───────────────────────────────────────────────────────────────────┘
```

**依赖铁律**（编译期靠 crate 边界强制，运行期靠 review）：

- 依赖方向唯一：`master → edge → core → common`，箭头单向，禁止反向。
- L4 只调 L3 暴露的接口，不直连数据库、不持有 agent 句柄。
- L3 只调 L2，不 import `master`，不读 UI，不做业务判定。
- L2 只调 L1 / L0，不能反向依赖 `edge`。
- L1 只依赖标准库 + `sqlx` + `tokio` + `serde` 与 L0，不向上调用。
- L0 无 IO，不依赖任何上层 crate。
- 跨层共享只允许两种形态：`Core` 的 `pub` 方法，或 `DomainEvent` 枚举。

---

## 3. crate 与目录树

```
smart1.0/
├── Cargo.toml                  # workspace: core / edge / master/src-tauri / common / ai-core
├── common/                     # L0：协议常量、领域模型、加密原语（无 IO）
├── ai-core/                    # L0：provider 抽象、prompt 组装、响应解析（无 OS 依赖）
├── core/                       # L2+L3+L4：package smartlink-core
│   └── src/
│       ├── lib.rs              # pub struct Core + pub async fn boot()
│       ├── app.rs              # 组装：加载 profile → 建 db → 起 edge → 起 AI
│       ├── preflight.rs        # 启动自检（282 行 → ≤200）
│       ├── shutdown.rs         # CancellationToken 统一退出
│       ├── database/           # 11 个存活文件（mod/ecdh/health/loot/transfers/
│       │                       #   listeners/write_queue/links/backup/crypto/error）
│       ├── logging.rs          # tracing + 落盘滚动，去 otel
│       ├── events/             # EventBus + DomainEvent + agent_events
│       ├── config.rs           # profile 解析（HCL/YAOTL）
│       ├── crypto.rs           # Demon ECDH / AES-CTR 封装；Phantom/Specter 走 common
│       ├── agents/             # AgentRegistry + liveness
│       ├── dispatch/           # CommandDispatcher + JobQueue + normalize
│       ├── payload_builder/    # mingw/nasm 构建流水
│       ├── sockets/            # SocketRelayManager（pivot/socks）
│       ├── screen_udp.rs       # 屏幕 UDP 通道（FEC + NACK reliable lane）
│       ├── frame_sink.rs       # 每路最新关键帧 + 单调序号（UI 直读）
│       ├── kb/                 # 本地 markdown 索引
│       ├── audit.rs            # 单用户本地审计表（不对外）
│       └── ai/                 # provider/ tools/ run.rs memory.rs knowledge.rs
│                               #   skill.rs confirm.rs（保留 skills/ 目录）
├── edge/                       # L3：package smartlink-edge
│   └── src/
│       ├── lib.rs              # 公开面：listeners / demon / api_error
│       ├── listeners/          # HTTP/HTTPS listener：http/ + manager + config
│       └── demon.rs            # Demon 帧解析 / INIT / ACK
├── master/
│   ├── src/                    # React/TS：sessions / terminal / files / screens + Knowledge
│   └── src-tauri/
│       └── src/
│           ├── lib.rs          # Builder + setup + 单实例锁(50199)
│           ├── commands/       # 14 个薄壳 command
│           ├── events.rs       # EventBus → app.emit
│           └── ai_events.rs    # AiRuntime broadcast → app.emit("ai:token")
├── agent/                      # demon(冻结) / archon / phantom / specter
└── skills/                     # 保留：AI 运行期读取
```

**新树里不再出现的目录**：`teamserver/`、`client/`、`client-cli/`、`api/`、`websocket/`、`auth/`、`rbac/`、`service/`、`webhook/`、`plugins/`、`mcp/`、`metrics.rs`、`rate_limiter.rs`、`session_ws.rs`、`prompts/`、`loop.py`、`.beads/`、`automatic-test/`（保留为独立测试目录，但不参与构建）。

---

## 4. `Core` 门面

```rust
// core/src/lib.rs —— 全进程唯一状态容器
pub struct Core {
    pub cfg: Arc<ProfileConfig>,      // 启动时加载，只读
    pub db: SqlitePool,               // 唯一连接池，WAL 模式
    pub bus: EventBus,                // broadcast<DomainEvent>，唯一 fan-out
    pub agents: AgentRegistry,        // 在线 agent 表 + 每 agent 任务队列
    pub jobs: JobQueue,               // 上传/下载/构建等长任务
    pub listeners: ListenerManager,   // 只含 HTTP/HTTPS
    pub payloads: PayloadBuilder,     // Demon/Archon/Phantom/Specter 构建
    pub pivots: SocketRelayManager,   // socket 转发
    pub screen: FrameSink,            // 屏幕帧汇聚（只存最新关键帧）
    pub kb: KnowledgeBase,            // 本地 markdown 索引
    pub ai: AiRuntime,                // provider 池 + 工具表 + 会话
    pub shutdown: CancellationToken,  // 统一退出信号
}

impl Core {
    /// 单进程入口：从 profile 起一个完整 Core。
    pub async fn boot(profile: &Path) -> Result<Arc<Self>, CoreError>;
}
```

`main` 创建一次 `Arc<Core>`，Tauri `manage`、AI 工具表、listener 回调、edge task 共享同一份。

**不要 `FromRef`**：command 签名直接写 `State<'_, Arc<Core>>`，取字段就是 `core.agents.list(...)`，不写 20 个 trait impl。

**不要 `unsafe`**：workspace 层 `unsafe_code = "forbid"`，`Core` 内部全部用 `tokio::sync::{RwLock, Mutex}` / 无锁 channel。

---

## 5. 事件流

### 旧设计（跨进程 + REST + WebSocket）

```
agent 回连 → teamserver HTTP /havoc
  → AgentRegistry 更新
  → EventBus.broadcast(OperatorMessage)
  → OperatorConnectionManager 推 WS
  → master WebSocket 收到
  → 前端 setState

AI token → teamserver /ai/run SSE
  → master api.rs reqwest 代理
  → 前端 EventSource
```

### v2 设计（同进程 + 内存通道）

1. agent 帧到达 `edge` → 解密 / 解帧 → `AgentFrame` 投进无界 channel。
2. `core` 消费帧 → `dispatch` 执行 → 写 SQLite → `bus.publish(DomainEvent)`。
3. `master/events.rs` 订阅 → `app.emit("agent:event", payload)` → 前端 `listen` 增量更新。
4. AI 是普通订阅者，消费同一总线；工具调用走 `CoreCommand` 直调 `Core`，不再绕 REST。

```
agent 回连 → edge::http handler
  → core.agents.checkin(...)
  → core.bus.broadcast(DomainEvent::AgentCheckin { .. })
  → master/events.rs → app.emit("agent:checkin", payload)
  → 前端 listen 回调

AI token → AiRuntime 内部 broadcast
  → master/ai_events.rs → app.emit("ai:token", chunk)
  → 前端流式渲染
```

**收益**：checkin 到渲染从 ~5–20 ms（loopback HTTP + WS 序列化）降到 ~0.1–0.5 ms；少开 2 个端口（REST + WS）。

---

## 6. 屏幕通道

屏幕帧**不进**事件总线（一帧一个事件会打死 webview）。规则：

| 项 | 定案 |
|---|---|
| 汇聚点 | `core.screen: FrameSink`，只保留每路最新关键帧 + 单调序号 |
| 传输 | `core/src/screen_udp.rs`（`ScreenUdpServer`）：FEC 数据 lane + NACK reliable lane |
| FEC | **P 帧 RS(11,2)/(11,3)、I 帧 RS(104,21)/(104,31)**，按丢包率切激进档；超 1200 B/片时按 `FecProfile::fit` 动态扩片；编解码路径唯一 |
| 加密 | 屏幕 UDP 用 AES-256-CTR，**不加 AEAD**（帧自带序号与长度校验） |
| 保活 | 10 s keepalive 帧 |
| 取帧 | 前端按需 `invoke("screen_frame", { seq })` 或 Tauri channel 推送；**不走 screen_ws** |
| 编码 | 服务端不转码：PNG / BMP / JPEG 三个 feature 原样入库（Phantom PNG、Specter BMP、Demon JPEG） |
| 协议依据 | `docs/SCREEN-STREAM-PROTOCOL.md` + `docs/SCREEN-ENCODER-RESEARCH.md`（保留） |

`master/src-tauri/src/screen_ws.rs` 在 P4 删除，对应的前端 `screen_ws` 客户端改走 channel。

---

## 7. AI 副驾驶

| 旧设计 | v2 |
|---|---|
| tool 发 HTTP 到 `localhost:50000/api/v1/...` | tool 直接调 `Arc<Core>` 方法，零序列化 |
| run 状态轮询 `/ai/run/:id` | `AiRuntime` 内部 broadcast `RunEvent`，前端订阅即推 |
| provider key 走 REST 配置 | 启动时从 profile 读，落 `core.ai.provider` |
| MCP 客户端走 `mcp_stdio.rs` 子进程 | **恢复**（外部 MCP 客户端，见 `PLAN-AI-EXTENSIONS.md` §3；服务端 `mcp/` 仍删） |
| KB import 走 `/api/v1/ai/kb/import` | Tauri command `ai_kb_import(path)` 直接调 `core.kb` |
| skill 目录被当插件 | `skills/` **保留**，由 `core/src/ai/skill.rs` 直接读盘 |

AI 保留并加强：多 provider 池、工具直调、流式 token、会话记忆、KB 检索；无确认弹窗 / 接管锁 / 租约（`PLAN-AI-EXTENSIONS.md` §11）。

---

## 8. Tauri 桥与单实例

`master/src-tauri` 只是薄壳，现有 20 个 command（13 `api::*` + 1 `screen_ws` + 6 `local_fs::*`）收敛为 **14 个**：

| 组 | command | 直调 |
|---|---|---|
| 会话 | `agent_list` / `agent_show` / `agent_exec` / `agent_kill` | `core.agents` / `core.dispatch` |
| 文件 | `agent_upload` / `agent_download` / `local_fs_*`（合并为 2 个） | `core.jobs` / `core::local_fs` |
| 监听 | `listener_list` / `listener_create` / `listener_toggle` | `core.listeners` |
| 载荷 | `payload_build` / `payload_list` | `core.payloads` |
| 屏幕 | `screen_frame` | `core.screen` |
| AI | `ai_run` / `ai_cancel` | `core.ai` |

其余能力（四视图数据、Knowledge、日志）全部走事件或 `agent_show` 聚合返回，不新增端点。

单实例：`SINGLE_INSTANCE_PORT = 50199`，后启动实例连入即把已有窗口提到前台；不建第二个 runtime、不建第二个 `Core`。

---

## 9. 旧模块 → 新归属

| 旧路径（`teamserver/src/`） | 非空行 | 新归属 |
|---|---:|---|
| `dispatch/` | 28,971 | `core/src/dispatch/` |
| `ai/` | 24,932 | `core/src/ai/`（→16,000–16,500） |
| `api/` | 20,839 | **删**（REST 面整体消失） |
| `listeners/` | 15,111 | `edge/src/listeners/`（删 ≈9,448，留 ≈5,663） |
| `payload_builder/` | 10,526 | `core/src/payload_builder/` |
| `websocket/` | 8,594 | **删**（`screen.rs` 312 删，`FrameSink` 保留在 core） |
| `database/` | 6,922 | `core/src/database/`（删 1,330） |
| `agents/` | 5,784 | `core/src/agents/` |
| `plugins/` | 4,460 | **删**（PyO3） |
| `demon/` | 3,667 | `edge/src/demon/` |
| `sockets/` | 2,786 | `core/src/sockets/` |
| `service/` | 2,750 | **删** |
| `auth/` | 2,700 | **删** |
| `audit/` | 2,420 | `core/src/audit.rs`（只留本地表） |
| `webhook/` | 1,769 | **删** |
| `agent_liveness/` | 1,075 | `core/src/agents/liveness.rs` |
| `rbac/` | 1,078 | **删** |
| `logging/` | 1,084 | `core/src/logging.rs`（去 otel） |
| `mcp/`（服务端） | 886 | **删** |
| `app/` | 726 | `core/src/app.rs` |
| `events.rs` | — | `core/src/events/mod.rs` |
| `screen_stream.rs` | — | `core/src/screen/stream.rs` |
| `screen_udp.rs` | 892 | `core/src/screen/udp.rs` |
| `image_format.rs` | — | `core/src/screen/image_format.rs` |
| `normalize.rs` | — | `core/src/dispatch/normalize.rs` |
| `preflight.rs` | 282 | `core/src/preflight.rs`（≤200） |
| `shutdown.rs` | 348 | `core/src/shutdown.rs` |
| `session_ws.rs` | — | **删** |
| `metrics.rs` / `rate_limiter.rs` / `corpus_capture.rs` | — | **删**（外部 MCP 客户端以 `ai/tools/mcp_client.rs` 恢复，见 `PLAN-AI-EXTENSIONS.md` §3） |

---

## 10. 落地顺序与工期

| 阶段 | 内容 | 乐观 | 保守 |
|---|---|---:|---:|
| P1 | 立 `core` 骨架，搬 database / logging / preflight / dispatch 底座 | 3 | 5 |
| P2 | 砍多用户面（auth/rbac/api/websocket/plugins/service/webhook/mcp/metrics） | 2 | 4 |
| P3 | 建 `edge`，接 HTTP listener + Demon 编解码 + 单进程组装 | 2 | 4 |
| P4 | 屏幕通道改 `FrameSink` + Tauri channel；AI broadcast 接 `ai:token` | 3 | 4 |
| P5 | 前端收敛四视图，删 api 客户端与 screen_ws | 2 | 3 |
| P6 | 测试网重接（单测 + E2E 六场景） | 3 | 4 |
| P7 | 打包验收（单 exe ≤80 MB、端口、日志） | 1 | 2 |
| P8 | 文档、出库、tag | 1 | 2 |
| **合计** | 单人全职，P8 与 P7 可重叠 | **17** | **28** |

对外口径：**17–22 工作日**。Demon 退役、跨平台签名另算。

每步验收：`cargo fmt --check` → `cargo clippy` → 裸 `cargo check` → `cargo test -p <crate> --lib -- --test-threads=1`。

---

## 11. 验收标准

1. `cargo build --release` 产出**单个** `SmartLink.exe`，≤ 80 MB，静态 CRT（Windows）。
2. 启动后 `netstat -ano | findstr SmartLink` 只看到 agent 回连端口，**没有** 50000 / 40056 / 9333。
3. 前端四视图（会话 / 终端 / 文件 / 屏幕）全部有数据，且 DevTools Network 面板里**零 XHR/fetch**。
4. AI run 启动 → token 流式推到前端；工具调用不产生任何 HTTP 请求。
5. Demon / Archon / Phantom / Specter 四类 agent 全部能回连、执行命令、上下文件、投屏。
6. SQLite 处于 WAL 模式，写入延迟 < 5 ms（1 万条事件压测）。
7. 日志：`logs/smartlink-YYYYMMDDHHMMSS-PPPPP.NN.log`，INFO 级能复盘一条完整 agent 命令的收发路径。
8. 代码规范：注释中文 ≥30%、无魔数、`pub` 字段有注释、enum 每值有注释、`rg "unsafe"` 零命中。
9. 单实例：重复启动只弹已有窗口，不产生第二个进程。

> 本文与 `PLAN-V2-COMPLETE.md` 冲突时，以 PLAN 的删除清单与工期为准，本文负责实现形态。