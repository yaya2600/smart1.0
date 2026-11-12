# SmartLink v2 架构 · 对标 RustDesk 单进程精简版

> 2026-11-12 立。替代 PLAN-SINGLE-PROCESS.md v1（v1 仍是 REST→Tauri command 1:1 平移，
> 不是真精简；v2 按 RustDesk 单二进制、事件驱动、通道优先的范式重做分层）。

## 一、对标 RustDesk 的取舍

RustDesk 客户端（ustdesk 单二进制）的关键特征，SmartLink v2 直接照搬：

| RustDesk 做法 | SmartLink v2 对应 | 砍掉的旧东西 |
|---|---|---|
| 单二进制，UI 与核心同进程 | SmartLink.exe = Tauri + core + edge 同进程 | teamserver 独立进程、master 远程 REST |
| 内部零 HTTP，模块间走 	okio::sync 通道 | Tauri command 直接调 Arc<Core> 方法 | pi/ 30+ REST 路由、service/ bridge |
| 事件总线 = roadcast::Sender，UI 订阅 | EventBus 一个 broadcast，Tauri 订阅后 pp.emit | operator WebSocket、audit webhook、session WS |
| 状态 = Arc<Mutex<Manager>> 一个大容器 | Core 一个 struct，所有子系统挂字段上 | FromRef 一堆样板、TeamserverState 20+ 字段 |
| 媒体通道独立 UDP lane + FEC | screen_udp 原样保留，独立 Tokio task pool | WSS 代理层（master 现在的 screen_ws.rs） |
| 外部连接只在 client↔peer 之间 | edge crate 只绑 agent 回连端口（443/80/53） | 内部 loopback REST + WS 端口 |

**SmartLink 必须保留的 C2 特征**（RustDesk 没有，但单用户 C2 不能砍）：
- Demon 二进制协议（0xDEADBEEF magic / AES-256-CTR / ECDH / monotonic CTR）
- ListenerManager（HTTP / DNS / SMB / external 端口复用）
- PayloadBuilderService（mingw-w64 + nasm 交叉编译）
- SocketRelayManager（pivot / socks 代理）
- Job 队列（agent 回连拉取任务）
- 多 agent 注册与生命周期

**AI 副驾驶按 RustDesk 媒体通道同款范式加强**：
- AI runtime 是一个 Tokio task，不是 REST 端点
- token 流式输出走 roadcast::Sender<AiTokenEvent>，Tauri 订阅后直接 mit("ai:token", ...)
- AI tool 调 Arc<Core> 方法，不再走 loopback HTTP（旧设计是 AI tool 发 localhost:REST 请求给自己，绕一圈）

## 二、五层架构（依赖只能向下，不能反向）

`
┌──────────────────────────────────────────────────────────────┐
│ L5  UI Bridge   master/src-tauri/                            │
│     Tauri command ──► core.method()  （直接 Rust 调用）        │
│     tauri::emit   ◄── EventBus.subscribe()  （broadcast）    │
└──────────────────────────────────────────────────────────────┘
┌──────────────────────────────────────────────────────────────┐
│ L4  Application Services   smartlink-core/src/services/      │
│     agent_ops / listener_ops / payload_ops / ai_ops          │
│     ── 纯 async fn，无 HTTP，无 Tauri 依赖                    │
└──────────────────────────────────────────────────────────────┘
┌──────────────────────────────────────────────────────────────┐
│ L3  Domain Core   smartlink-core/src/domain/                 │
│     AgentRegistry / ListenerManager / JobQueue /             │
│     KnowledgeBase / AiRun / MemoryStore / SocketRelay        │
│     ── 状态在 Arc<RwLock<>> 或 tokio::sync 内部              │
└──────────────────────────────────────────────────────────────┘
┌──────────────────────────────────────────────────────────────┐
│ L2  Infrastructure   smartlink-core/src/infra/               │
│     Database (sqlx) / EventBus (broadcast) / Shutdown /     │
│     Logging / WriteQueue                                      │
└──────────────────────────────────────────────────────────────┘
┌──────────────────────────────────────────────────────────────┐
│ L1  Edge Protocol   smartlink-edge/  （独立 crate）           │
│     Agent HTTP callback (Axum，仅 /havoc + external)         │
│     Demon binary parser                                      │
│     UDP screen channel                                        │
│     ── 全仓库唯一碰外部端口的层                                │
└──────────────────────────────────────────────────────────────┘
`

**依赖方向铁律**：
- L5 可以调 L4/L3/L2/L1
- L4 可以调 L3/L2，**不能**调 L5（UI 事件只出不进）
- L3 只能调 L2，**不能**调 L4/L5
- L2 只能调标准库 + sqlx + tokio
- L1 可以调 L2/L3（把外部请求翻译成 domain 调用），**不能**调 L5

## 三、Crate 布局（精简到 3 个业务 crate）

`
smart1.0/
├── ai-core/                    # 不动：纯 AI 原语（context 压缩 / budget / loop guard）
├── common/                     # 不动：Profile / OperatorMessage 等共享类型
├── core/                       # = smartlink-core，L2+L3+L4
│   └── src/
│       ├── lib.rs              # pub struct Core { ... }  ← 唯一状态容器
│       ├── infra/
│       │   ├── mod.rs
│       │   ├── db.rs           # 从 teamserver/src/database/ 整树搬
│       │   ├── bus.rs          # 从 teamserver/src/events.rs 搬（EventBus）
│       │   ├── shutdown.rs
│       │   └── logging.rs
│       ├── domain/
│       │   ├── mod.rs
│       │   ├── agent.rs        # AgentRegistry + AgentLiveness（agents/ + agent_liveness/）
│       │   ├── listener.rs      # ListenerManager（listeners/ 砍 external bridge）
│       │   ├── job.rs          # CommandDispatcher + JobQueue（dispatch/ 整树）
│       │   ├── payload.rs      # PayloadBuilderService（payload_builder/）
│       │   ├── pivot.rs         # SocketRelayManager（sockets/）
│       │   ├── screen.rs        # screen_stream + screen_udp + image_format
│       │   └── crypto.rs        # Demon ECDH + AES-256-CTR（agents/crypto.rs + database/ecdh.rs）
│       ├── services/
│       │   ├── mod.rs
│       │   ├── agent_ops.rs    # Tauri command 直接调的操作函数
│       │   ├── listener_ops.rs
│       │   ├── payload_ops.rs
│       │   └── system_ops.rs
│       └── ai/                 # AI 整树搬入（run/memory/knowledge/skill/provider/tools/kb）
│           ├── mod.rs
│           ├── run.rs          # AiRuntime（Tokio task，broadcast token）
│           ├── memory.rs
│           ├── knowledge.rs
│           ├── skill.rs
│           ├── confirm.rs
│           ├── provider/
│           ├── tools/          # 工具直接调 Arc<Core>，不再走 loopback HTTP
│           └── kb/
├── edge/                       # 新 crate：L1，替代 agent-callback/
│   └── src/
│       ├── lib.rs              # pub async fn run_agent_listener(core: Arc<Core>, port: u16)
│       ├── http.rs             # Axum router，仅 /havoc + external listener 路径
│       ├── demon.rs            # 从 teamserver/src/demon/ 搬（parser + init + ack）
│       └── udp_screen.rs       # screen_udp 独立 task
├── master/src-tauri/           # L5
│   └── src/
│       ├── lib.rs              # Tauri Builder + setup(Arc<Core>) + 起 edge task
│       ├── commands/           # 薄壳，每个 command 就是一行 core.xxx()
│       │   ├── mod.rs
│       │   ├── agent.rs
│       │   ├── listener.rs
│       │   ├── payload.rs
│       │   ├── ai.rs
│       │   └── system.rs
│       ├── events.rs           # EventBus subscribe → app.emit 桥
│       └── ai_events.rs        # AiRuntime broadcast → app.emit("ai:token")
└── teamserver/                 # P2 完成后整个目录删除
`

**砍干净的目录**（不再出现在新结构里）：
- 	eamserver/src/api/（30+ REST 路由，~35% 旧代码）
- 	eamserver/src/websocket/（operator WS，~8%）
- 	eamserver/src/auth/ + bac/ + ate_limiter.rs（单用户不需要）
- 	eamserver/src/mcp/ + mcp_stdio.rs（外部 MCP 桥，单用户内置）
- 	eamserver/src/plugins/ + PyO3（~3%，-30 MB）
- 	eamserver/src/metrics.rs（Prometheus，桌面不需要）
- 	eamserver/src/webhook/ + service/（外部通知桥，~3%）
- 	eamserver/src/audit/ 砍到最小（只留 SQLite 本地表）
- 	eamserver/src/corpus_capture.rs（测试专用）
- client/（egui 旧 GUI）
- client-cli/（AI CLI 独立客户端）

## 四、Core 状态容器（唯一的 Arc<Core>）

`ust
// core/src/lib.rs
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

    // AI runtime（L4 业务服务，但状态挂这里方便 Tauri command 直调）
    pub ai: AiRuntime,
}

impl Core {
    /// 单进程入口：从 profile 起一个完整 Core。
    pub async fn boot(profile_path: &Path) -> Result<Arc<Self>, CoreError> { /* ... */ }
}
`

**为什么不要 FromRef**：RustDesk 风格，Tauri command 直接 	auri::State<Arc<Core>>，
取字段就是 core.agents.list(...)，没有 20 个 FromRef impl。

## 五、事件流（对比旧设计）

### 旧设计（跨进程 + HTTP + WS）
`
agent 回连 → teamserver HTTP /havoc
  → AgentRegistry 更新
  → EventBus.broadcast(OperatorMessage)
  → OperatorConnectionManager 推 WS
  → master WebSocket 收到
  → 前端 setState
AI token → teamserver /ai/run SSE
  → master api.rs reqwest 代理
  → 前端 EventSource
`

### v2 设计（同进程 + 通道）
`
agent 回连 → edge::http handler
  → core.agents.checkin(...)
  → core.bus.broadcast(DomainEvent::AgentCheckin{..})
  → master/events.rs 订阅分支 → app.emit("agent:checkin", payload)
  → 前端 addEventListener
AI token → AiRuntime task 内部 broadcast
  → master/ai_events.rs 订阅 → app.emit("ai:token", chunk)
  → 前端流式渲染
`

**关键收益**：
- agent checkin 到前端渲染的延迟：旧设计 ~5-20ms（HTTP loopback + WS 序列化），v2 ~0.1-0.5ms（内存通道 + JSON 一次序列化给 webview）
- AI token 流式：旧设计 SSE 绕一圈，v2 broadcast 直推
- 少开 2 个端口（REST 50000 + WS 40056），只留 agent 回连端口

## 六、AI 副驾驶加强点（相对旧 teamserver）

| 旧设计 | v2 加强 |
|---|---|
| AI tool 发 HTTP 到 localhost:50000/api/v1/... | AI tool 直接调 Arc<Core> 方法，零序列化 |
| AI run 状态轮询 /ai/run/:id | AiRuntime 内部 broadcast RunEvent，前端订阅即推 |
| Provider key 走 REST 配置 | 启动时从 profile 读，存在 core.ai.provider 字段 |
| MCP 客户端走 mcp_stdio.rs 子进程 | 保留，但直接 	okio::process::Command，不走 REST 桥 |
| Knowledge import 走 /api/v1/ai/kb/import | Tauri command i_kb_import(path) 直接调 |

## 七、工作量重估（对比 v1）

v1 估 15-20 工作日。v2 因为**砍掉了 REST→Tauri command 的 1:1 平移工作**，
但**新增了分层重构和通道改造**，净工作量基本持平，但产出质量更高：

| 阶段 | v1 估时 | v2 估时 | 变化原因 |
|---|---|---|---|
| P1 立 core crate，搬 database/agents/ai | 4-5d | 4-5d | 不变 |
| P2 砍 REST/auth/ws/pyo3/plugins | 2-3d | 2-3d | 不变 |
| P3 edge crate（agent HTTP + demon） | 1-2d | 1-2d | 不变 |
| P4 Tauri commands 桥 | 4-5d | **2-3d** | 不用 1:1 翻译 REST，直接写薄壳调 core 方法 |
| P5 EventBus→tauri::emit | 1-2d | 1-2d | 不变 |
| P6 屏幕流改造 | 1-2d | **0.5-1d** | 砍掉 WSS 代理，UDP 直出 |
| P7 E2E + bundle | 2-3d | 2-3d | 不变 |
| **新增 P8 分层重构**（L2/L3/L4 拆分） | — | **2-3d** | v1 没分层，core 会变成大泥球 |
| **合计** | 15-20d | **15-19d** | 砍 REST 桥的时间 = 分层的时间 |

## 八、落地顺序（每步 cargo check -p smartlink-core 通过才下一步）

1. **P1a** 搬 database/ → core/src/infra/db.rs（~1.5 万行）
2. **P1b** 搬 vents.rs → core/src/infra/bus.rs
3. **P1c** 搬 gents/ + gent_liveness/ → core/src/domain/agent.rs
4. **P1d** 搬 listeners/ → core/src/domain/listener.rs（砍 external bridge）
5. **P1e** 搬 dispatch/ → core/src/domain/job.rs
6. **P1f** 搬 demon/ + gents/crypto.rs → core/src/domain/crypto.rs
7. **P1g** 搬 sockets/ → core/src/domain/pivot.rs
8. **P1h** 搬 screen_stream.rs + screen_udp.rs + image_format.rs → core/src/domain/screen.rs
9. **P1i** 搬 i/ 整树 → core/src/ai/（最后搬，依赖前面所有 domain）
10. **P2** 删 	eamserver/src/api/、websocket/、uth/、bac/、plugins/、metrics.rs、webhook/、service/、mcp/、corpus_capture.rs
11. **P3** 建 dge/ crate，把 demon/ + agent HTTP handler 从 teamserver 抽出来
12. **P4** 写 master/src-tauri/src/commands/ 薄壳
13. **P5** 写 master/src-tauri/src/events.rs 桥
14. **P6** 屏幕流切到 UDP 直出
15. **P7** E2E + bundle ≤ 80 MB

## 九、验收标准

- cargo build --release 产出单个 SmartLink.exe，≤ 80 MB
- 启动后只绑 agent 回连端口（默认 4430/8080/5353），**不绑** 50000/40056
- 前端打开 → 看到 agent 列表（不经过任何 HTTP 请求）
- AI run 启动 → token 流式推到前端（< 1ms 延迟）
- Demon agent 回连 → 前端 100ms 内看到新会话
- 单用户，无登录页，无 operator 切换
- 日志：logs/smartlink-YYYYMMDDHHMMSS-PPPPP.NN.log，INFO 级能复盘完整请求路径

当前:SmartLink v2 架构对标 RustDesk / 五层分层 + 3 crate 布局落盘 / 下一步从 P1a 搬 database/ 开始
