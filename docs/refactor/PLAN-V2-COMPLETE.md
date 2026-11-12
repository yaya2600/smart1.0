# SmartLink v2 完整重构计划 · PLAN-V2-COMPLETE

> 2026-11-12 立。v1.1：追加 D10-D20（DNS/SMB listener、agent_events、normalize、AI 通用通道、MCP 外部桥、webhook、preflight、测试瘦身）。v1.2：追加 D21-D28（加密/压缩精简：砍 sha3/argon2/ws_hmac/rcgen-aws-lc/FEC 动态分支/PNG-BMP/KB deflate，JPEG-only，静态证书，FEC 固定 K8 M2）。
> 本文件是 v2 单进程精简版的**唯一开工依据**。配套架构图见 `docs/refactor/ARCH-V2-RUSTDESK.md`。
> v1 方案 `PLAN-SINGLE-PROCESS.md` 已作废，仅留档。

---

## 0. 一页摘要

| 项 | 内容 |
|---|---|
| **目标** | teamserver + master 合并为单二进制 `SmartLink.exe`；对标 RustDesk 单进程、内存通道、事件驱动；保留 C2 核心（Demon 协议 / HTTP listener / payload 构建 / socket pivot / job 队列）；AI 副驾驶全留并加强 |
| **最终 listener** | 只剩 **HTTP** + **external 转发**两种。DNS(UDP 53) / SMB(named pipe) 全砍 |
| **砍（累计 ~240k 行）** | REST 30+ 路由、operator WS、auth/RBAC/rate_limiter、PyO3（-30 MB）、client-cli、egui client、webhook、mcp_stdio、metrics、corpus_capture、loopback HTTP、DNS listener、SMB listener、external bridge、opsec 警告、agent_events、normalize 中间件、main_tests、screen_ws、AI `teamserver_api`、AI `mcp_client`、audit webhook、preflight 简化、测试网瘦身、ws_hmac 信封、argon2/sha3、rcgen/aws-lc-rs 动态证书、KB deflate 导入、PNG/BMP 解码 |
| **加密/压缩策略** | agent 传输 AES-256-CTR（Demon frozen）/ AES-256-GCM（ECDH Phantom/Specter）；屏幕 UDP AES-256-CTR 无 AEAD；TLS rustls+ring（静态证书）；FEC 固定 K=8 M=2；截图 JPEG-only；不做 HTTP gzip、不做 DB 落盘加密（文件系统权限为界） |
| **留（存活核心 ~130k 行）** | Demon/Archon/Phantom/Specter agent 协议、AI 整树 ~22k、screen_udp ~42k、dispatch ~20k、HTTP listener ~4k、payload_builder ~6k（去测试）、core infra ~10k、edge ~6k、master commands ~1k、集成测试 ~10k |
| **新结构** | 3 个业务 crate：`smartlink-core`（L2+L3+L4）/ `smartlink-edge`（L1）/ `master`（L5 Tauri）；`ai-core` 与 `common` 不动 |
| **单二进制** | `master/src-tauri/` 启动时 `Core::boot(profile)` 起 core 与 edge，只暴露 HTTP listener 端口，不开内部 REST/WS |
| **工期** | **14–18 工作日**（单人全职，约 3–4 周）；P0 已完成 |
| **体积目标** | `SmartLink.exe` bundle ≤ 80 MB（PyO3 砍掉后预计 50–60 MB） |

---

## 1. 背景与决策

### 1.1 为什么合并

1. v1 方案（teamserver 独立进程 + master REST 调用）跨进程通道原封不动，延迟高、部署复杂。
2. 对标 RustDesk 单二进制、内存通道、broadcast 事件总线。
3. 单用户场景，不再考虑多人协作、RBAC、审计 webhook。

### 1.2 非目标

- **不做**：多人 operator、RBAC、外部 webhook、Prometheus、Python 插件生态。
- **不做**：agent 协议改造（Demon 0xDEADBEEF / AES-256-CTR / ECDH 一字不改）。
- **不做**：UI 框架更换。
- **不做**：数据库迁移（SQLite schema 不动）。
- **不做**：DNS(UDP 53) / SMB(named pipe) 回连。

### 1.3 决策清单（已拍板，不可动摇）

| 编号 | 决策 | 理由 |
|---|---|---|
| D1 | 单进程，teamserver + master = `SmartLink.exe` | 砍跨进程通信 |
| D2 | 单机单用户，砍登录/operator 切换/RBAC/rate limiter/audit webhook | 不为不存在的用户群设计 |
| D3 | PyO3 / Python 插件砍掉 | -30 MB 体积 |
| D4 | `client-cli` 独立 CLI 砍掉 | AI 内置 master |
| D5 | AI 全留并加强 | tool 直接调 `Arc<Core>` |
| D6 | 五层分层（L5/L4/L3/L2/L1），依赖只能向下 | 防止大泥球 |
| D7 | 3 个业务 crate | 边界清晰 |
| D8 | 对标 RustDesk：单 `Arc<Core>`、EventBus 唯一 fan-out、内部零 HTTP | 内存通道 |
| D9 | agent 协议 / listener / payload 构建 / socket pivot / job 队列保留 | C2 核心价值 |
| **D10** | **砍 DNS listener（UDP 53）** | Archon DoH 走 443 到 HTTP listener，UDP DNS 隧道无对应客户端 |
| **D11** | **砍 SMB listener（named pipe）** | 单用户外网不用；内网横向靠 socket pivot |
| **D12** | **砍 `agent_events.rs`（25.3k 行）** | 构建 Havoc OperatorMessage 给 operator WS 推送，WS 已砍 |
| **D13** | **砍 `normalize.rs`（7k 行）HTTP 路径归一化** | 只服务 30+ REST 路由，agent callback 路径固定 |
| **D14** | **砍 AI `teamserver_api` 通用通道（`ai/tools/api.rs` 211 行）** | tool 直接调 `Arc<Core>`，不再需要通用命令面 |
| **D15** | **砍 AI `mcp_client.rs`（920 行）** | 外部 MCP server 接入，单用户内置 AI 不插外部 MCP |
| **D16** | **砍 `listeners/external.rs` / `opsec.rs` / `summary.rs` / `events.rs` / `rate_limiters.rs`** | external 转发 / opsec 警告 / WS response shape / 事件 action / 单用户限流 |
| **D17** | **砍 `master/src-tauri/src/screen_ws.rs`（261 行）** | WSS 代理，UDP 直出后无调用者 |
| **D18** | **砍 `audit/webhook.rs`** | 外部 webhook 推送 |
| **D19** | **`preflight.rs` 从 11.6k 行简化到 ≤200 行** | 只保留 master key roundtrip 验证 |
| **D20** | **测试瘦身**：agents/tests 15k → 2k，listeners/tests 6.5k → 2k，dispatch/tests 3.4k → 1.5k，payload_builder/tests 4.2k → 2k，audit/tests/query 1.4k → 0，sockets/tests 1.6k → 0.5k | 单用户场景不需要这么厚的测试网，留集成 smoke |
| **D21** | **砍 `sha3` 依赖** | Cargo.toml 里有声明但代码零引用（`sha3::` 无任何调用），纯死依赖 |
| **D22** | **砍 `argon2` + `auth/password.rs` + `database/operators.rs`** | D2 已砍 RBAC，单用户无登录无密码，argon2 KDF 无调用者 |
| **D23** | **砍 `common/src/crypto/ws_hmac.rs`（10.5k）operator HMAC 信封** | D1 单进程 + D8 内部零 HTTP，operator WS 已不存在，HMAC 信封无对端 |
| **D24** | **TLS 用 profile 预置静态自签证书，砍 `rcgen` + `x509-parser` + `aws-lc-rs`** | 证书不再运行时签发；rcgen 拉 aws-lc-rs ~1.5MB 依赖图，静态证书文件省掉整棵树 |
| **D25** | **FEC 固定 K=8 M=2，砍动态 M=1..4 分支** | 单用户固定冗余度，编码路径固定，省 GF(256) 系数表分支 |
| **D26** | **截图编码统一 JPEG-only，砍 PNG/BMP 解码** | agent（specter/phantom）直发 JPEG，server 不再做 PNG/BMP→JPEG 转码；image crate 只留 `jpeg` feature |
| **D27** | **砍 AI KB `inflate.rs`（17.7k deflate 导入）** | KB = 纯 markdown 目录直接读，不支持 zip/压缩包导入 |
| **D28** | **屏幕通道保持 AES-256-CTR 无 AEAD（不动）** | 已是最快路径，每包省 16B GCM tag；被篡改密文交给 H.264 解码器丢弃，可接受 |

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

依赖方向：L5 可调 L4/L3/L2/L1；L4 可调 L3/L2；L3 只能调 L2；L2 只依赖标准库 + sqlx + tokio；L1 可调 L2/L3，不能调 L5。

### 2.2 Crate 布局

```
smart1.0/
├── ai-core/                 # 不动：纯 AI 原语
├── common/                  # 不动：Profile / 共享类型
├── core/                    # = smartlink-core，L2+L3+L4
│   └── src/
│       ├── lib.rs           # pub struct Core { ... }
│       ├── infra/            # db/ + bus.rs + shutdown.rs + logging/
│       ├── domain/          # agent/ + listener/(仅 HTTP) + job/ + payload/ + pivot/ + screen/ + crypto.rs
│       ├── services/        # agent_ops / listener_ops / payload_ops / system_ops
│       └── ai/              # run/memory/knowledge/skill/confirm/provider/kb/tools/(只留 exec/transfer/kill/knowledge/memory/screen/workspace/listener)
├── edge/                    # L1
│   └── src/
│       ├── lib.rs
│       ├── http.rs          # 仅 /havoc HTTP callback
│       ├── demon/            # 从 teamserver/src/demon/ 搬
│       └── udp_screen.rs
├── master/src-tauri/        # L5
│   └── src/
│       ├── lib.rs           # Tauri Builder + setup(Arc<Core>) + 起 edge task
│       ├── commands/        # agent/listener/payload/ai/system 薄壳
│       ├── events.rs        # EventBus subscribe → app.emit
│       ├── ai_events.rs      # AiRuntime broadcast → app.emit("ai:token")
│       ├── local_fs.rs      # 保留
│       ├── tls.rs            # 保留
│       └── logging.rs       # 保留
└── teamserver/              # P8 完成后整个目录删除
```

### 2.3 Core 状态容器

```rust
// core/src/lib.rs（目标形态）
pub struct Core {
    // L2
    pub db: Database,
    pub bus: EventBus,
    pub shutdown: ShutdownController,

    // L3
    pub agents: AgentRegistry,
    pub listeners: ListenerManager,   // 只剩 HTTP + external 内部转发
    pub jobs: CommandDispatcher,
    pub payloads: PayloadBuilderService,
    pub pivots: SocketRelayManager,
    pub screen: ScreenManager,

    // AI runtime
    pub ai: AiRuntime,
}

impl Core {
    pub async fn boot(profile_path: &Path) -> Result<Arc<Self>, CoreError> { /* ... */ }
}
```

### 2.4 事件流

旧：agent → HTTP /havoc → AgentRegistry → EventBus → OperatorConnectionManager → WS → master WS → 前端。延迟 5–20 ms。

v2：agent → edge::http handler → `core.agents.checkin(...)` → `core.bus.broadcast(DomainEvent::AgentCheckin{..})` → master/events.rs 订阅分支 → `app.emit("agent:checkin", payload)` → 前端 addEventListener。延迟 0.1–0.5 ms。

AI token：旧 SSE 绕一圈，v2 `broadcast::Sender<AiTokenEvent>` 直推。

---

## 3. 文件搬迁映射表

> 行数基于 2026-11-12 实测。每搬一个文件跑 `cargo check -p smartlink-core`（或 `-p smartlink-edge`）。

### 3.1 L2 Infrastructure（core/src/infra/）

| 源（teamserver/src/） | 目标 | 行数 | 备注 |
|---|---|---|---|
| database/mod.rs | infra/db/mod.rs | 351 | 改 pub use；删 operators.rs 相关 |
| database/error.rs | infra/db/error.rs | 148 | 直搬 |
| database/audit.rs | infra/db/audit.rs | 449 | 砍 webhook 调用，只留 SQLite 表 |
| database/audit_pruner.rs | infra/db/audit_pruner.rs | 191 | 直搬 |
| database/agent_groups.rs | infra/db/agent_groups.rs | 325 | 直搬 |
| database/backup.rs | infra/db/backup.rs | 236 | 直搬 |
| database/crypto.rs | infra/db/crypto.rs | 174 | 直搬 |
| database/ecdh.rs | infra/db/ecdh.rs | 673 | 直搬 |
| database/health.rs | infra/db/health.rs | 545 | 直搬 |
| database/links.rs | infra/db/links.rs | 243 | 直搬 |
| database/listener_access.rs | infra/db/listener_access.rs | 132 | 直搬 |
| database/listeners.rs | infra/db/listeners.rs | 313 | 直搬 |
| database/loot.rs | infra/db/loot.rs | 438 | 直搬 |
| database/transfers.rs | infra/db/transfers.rs | 418 | 直搬 |
| database/write_queue.rs | infra/db/write_queue.rs | 278 | 直搬 |
| database/operators.rs | **删除** | 233 | 单用户 |
| events.rs | infra/bus.rs | ~8k（拆分后） | EventBus + DomainEvent 留下；OperatorConnectionManager 删 |
| shutdown.rs | infra/shutdown.rs | 14,926 | 直搬（可能也精简，先搬） |
| logging/ | infra/logging/ | 1,084 | 整树搬 |
| preflight.rs | infra/preflight.rs | ≤200 | **D19 简化**：只保留 master key roundtrip |
| **小计存活** | | **~33k** | |

### 3.2 L3 Domain（core/src/domain/）

| 源 | 目标 | 存活行数 | 备注 |
|---|---|---|---|
| agents/（20 文件去 41 测试） | domain/agent/ | ~5k | 测试砍到 2k |
| agent_liveness/（5 文件） | domain/agent/liveness.rs | ~1k | 并入 |
| listeners/（HTTP 部分） | domain/listener/http/ | ~4.3k | D10/D11/D16 砍 DNS/SMB/external/opsec/summary/events/rate_limiters |
| listeners/manager/ | domain/listener/manager/ | ~0.9k | 只留 HTTP runtime |
| listeners/tests/ | 留 ~2k | 2k | 只留 HTTP lifecycle 测试 |
| dispatch/（103 文件去测试） | domain/job/ | ~20k | 测试砍到 1.5k |
| payload_builder/（44 文件去测试） | domain/payload/ | ~6.5k | 测试砍到 2k |
| sockets/（22 文件去测试） | domain/pivot/ | ~1.2k | 测试砍到 0.5k |
| screen_stream.rs | domain/screen/stream.rs | 25k | 直搬 |
| screen_udp.rs | domain/screen/udp.rs | 42k | 直搬 |
| image_format.rs | domain/screen/image_format.rs | 3k | 直搬 |
| agent_events.rs | **删除** | 0 | **D12**：WS 推送构建器 |
| normalize.rs | **删除** | 0 | **D13** |
| **小计存活** | | **~107k** | |

### 3.3 AI 整树（core/src/ai/）

| 源 | 目标 | 存活行数 | 备注 |
|---|---|---|---|
| ai/mod.rs | ai/mod.rs | 254 | 改 pub use |
| ai/run.rs | ai/run.rs | 3,559 | AiRuntime 核心 |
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
| ai/tools/exec.rs | ai/tools/exec.rs | 243 | 直搬，改 `Arc<Core>` |
| ai/tools/transfer.rs | ai/tools/transfer.rs | 201 | 直搬 |
| ai/tools/kill.rs | ai/tools/kill.rs | 65 | 直搬 |
| ai/tools/knowledge.rs | ai/tools/knowledge.rs | 330 | 直搬 |
| ai/tools/memory.rs | ai/tools/memory.rs | 335 | 直搬 |
| ai/tools/screen.rs | ai/tools/screen.rs | 381 | 直搬 |
| ai/tools/workspace.rs | ai/tools/workspace.rs | 545 | 直搬 |
| ai/tools/listener.rs | ai/tools/listener.rs | 28 | 直搬 |
| ai/tools/mod.rs | ai/tools/mod.rs | ~500 | 改造：删 api/mcp_client 注册 |
| ai/tools/api.rs | **删除** | 0 | **D14** |
| ai/tools/mcp_client.rs | **删除** | 0 | **D15** |
| **小计存活** | | **~22k** | |

### 3.4 L1 Edge（smartlink-edge/）

| 源 | 目标 | 存活行数 | 备注 |
|---|---|---|---|
| demon/（11 文件） | edge/src/demon/ | 3,667 | parser + init + ack |
| api/ 里 /havoc router 部分 | edge/src/http.rs | ~1.5k | 从 api/ 摘出，只留 HTTP agent callback |
| **新建** edge/src/lib.rs | | ~200 | `run_agent_listener(core, port)` |
| **新建** edge/src/udp_screen.rs | | ~100 | 起 screen_udp task |
| **小计存活** | | **~5.5k** | |

### 3.5 删除清单（不搬，直接删）

| 路径 | 行数 | 决策 |
|---|---|---|
| teamserver/src/api/（50 文件） | 20,839 | REST 全砍 |
| teamserver/src/websocket/（27 文件） | 8,594 | operator WS |
| teamserver/src/auth/（8 文件） | 2,700 | 单用户无登录 |
| teamserver/src/rbac/（5 文件） | 1,078 | 无权限矩阵 |
| teamserver/src/service/（13 文件） | 2,750 | REST 桥接 |
| teamserver/src/mcp/（3 文件） | 886 | 外部 MCP 桥 |
| teamserver/src/mcp_stdio.rs | 4,756 | 子进程桥 |
| teamserver/src/plugins/（10 文件） | 4,460 | PyO3 |
| teamserver/src/webhook/（7 文件） | 1,769 | 外部通知 |
| teamserver/src/metrics.rs | 8,965 | Prometheus |
| teamserver/src/rate_limiter.rs | 10,327 | 单用户不限流 |
| teamserver/src/session_ws.rs | 4,687 | session WS |
| teamserver/src/corpus_capture.rs | 13,366 | 测试专用 |
| client/（egui 旧 GUI） | ~50k | 已被 master 替代 |
| client-cli/（AI CLI） | ~8k | AI 内置 master |
| **teamserver/src/listeners/dns/**（3 文件） | 1,493 | D10 |
| **teamserver/src/listeners/smb.rs** + 测试 | 814 | D11 |
| **teamserver/src/listeners/external.rs** | 182 | D16 |
| **teamserver/src/listeners/opsec.rs** | 226 | D16 |
| **teamserver/src/listeners/summary.rs** | 265 | D16 |
| **teamserver/src/listeners/events.rs** | 112 | D16 |
| **teamserver/src/listeners/rate_limiters.rs** | 260 | D16 |
| **teamserver/src/agent_events.rs** | 25,298 | D12 |
| **teamserver/src/normalize.rs** | 7,006 | D13 |
| **teamserver/src/main_tests.rs** | 1,251 | teamserver 整体要删 |
| **master/src-tauri/src/screen_ws.rs** | 261 | D17 |
| **teamserver/src/ai/tools/api.rs** | 211 | D14 |
| **teamserver/src/ai/tools/mcp_client.rs** | 920 | D15 |
| **teamserver/src/audit/webhook.rs** + 测试 | 162 | D18 |
| **preflight.rs 砍瘦身** | ~11.4k | D19 |
| **agents/tests/ 砍瘦身** | ~13k | D20 |
| **listeners/tests/ 砍瘦身** | ~4.5k | D20 |
| **dispatch/tests/ 砍瘦身** | ~1.9k | D20 |
| **payload_builder/tests/ 砍瘦身** | ~2.2k | D20 |
| **audit/tests/query/** | 1,442 | D20 |
| **sockets/tests/ 砍瘦身** | ~1.1k | D20 |
| **common/src/crypto/ws_hmac.rs** | 10.5k | D23 |
| **teamserver/src/auth/password.rs** + operators.rs 密码相关 | ~3k | D22 |
| **teamserver/src/ai/kb/import/inflate.rs** | 17.7k | D27 |
| **rcgen + x509-parser + aws-lc-rs 依赖图** | ~1.5MB 二进制 | D24 |
| **累计删除** | **~240k** | |

---

## 4. 阶段拆解（P0–P8）

### P0 · 文档与骨架（已完成）

- 工时：0.5 d（已花）
- 已完成：core 骨架、ARCH-V2-RUSTDESK.md、本 PLAN、workspace members
- 验收：`cargo check -p smartlink-core` 通过

### P1 · 立 core crate，搬 L2 Infra（3–4 d，砍后缩短）

- **P1a**：搬 `database/`（删 operators.rs）到 `core/src/infra/db/`
- **P1b**：拆 `events.rs`，EventBus 本体到 `infra/bus.rs`（OperatorConnectionManager 删）
- **P1c**：搬 `shutdown.rs`、`logging/`
- **P1d**：`preflight.rs` 简化到 ≤200 行（D19）
- 验收：`cargo check -p smartlink-core` 通过；database 单测绿

### P2 · 砍 REST / auth / WS / PyO3 / DNS / SMB（2 d）

- **P2a**：从 `api/` 摘 `/havoc` HTTP router 到 edge（临时），其余 api/ 删
- **P2b**：删 `websocket/` `auth/` `rbac/` `service/` `webhook/` `mcp/` `mcp_stdio.rs` `plugins/` `metrics.rs` `rate_limiter.rs` `session_ws.rs` `corpus_capture.rs`
- **P2c**：删 `client/` `client-cli/`
- **P2d**：删 `listeners/dns/` `listeners/smb.rs` `listeners/external.rs` `listeners/opsec.rs` `listeners/summary.rs` `listeners/events.rs` `listeners/rate_limiters.rs`
- **P2e**：删 `agent_events.rs` `normalize.rs` `main_tests.rs`
- **P2f**：删 `audit/webhook.rs`
- 验收：`cargo check -p red-cell` 通过；Archon HTTP 回连成功

### P3 · edge crate（1–2 d）

- **P3a**：立 `edge/` crate
- **P3b**：搬 `demon/` 到 `edge/src/demon/`
- **P3c**：`/havoc` router 移到 `edge/src/http.rs`，调 `Arc<Core>`
- **P3d**：起 `screen_udp` task
- 验收：Archon 回连 edge 端口，agent checkin 事件被 EventBus 收到

### P4 · Tauri commands 桥（2 d）

- **P4a**：`master/src-tauri/src/lib.rs` setup：`Core::boot(profile)` 起 core
- **P4b**：新建 `commands/agent.rs` `commands/listener.rs` `commands/payload.rs` `commands/system.rs`，薄壳一行
- **P4c**：删 `master/src-tauri/src/api.rs`（1204 行 reqwest 代理）+ `screen_ws.rs`（D17）
- **P4d**：前端 React 改 invoke 路径
- 验收：sessions / listeners 页通；netstat 看不到 50000 / 40056

### P5 · AI 整树搬入（2–3 d，砍后缩短）

- **P5a**：搬 AI 非 tools/ 部分（run/memory/knowledge/skill/confirm/provider/kb）
- **P5b**：搬 AI tools：只留 exec/transfer/kill/knowledge/memory/screen/workspace/listener；删 api.rs + mcp_client.rs（D14/D15）；tool 持有 `Arc<Core>`
- **P5c**：新建 `master/src-tauri/src/ai_events.rs`，订阅 AiTokenEvent broadcast
- **P5d**：前端 AI 聊天窗改 `listen("ai:token", ...)`
- 验收：AI 聊天流式输出；tool 调 agent_exec 真实执行命令

### P6 · EventBus → tauri::emit（1 d）

- **P6a**：新建 `master/src-tauri/src/events.rs`，订阅 DomainEvent 分发到 `app.emit`
- **P6b**：前端改 `listen("agent:checkin", ...)` 代替 WS
- 验收：agent checkin 到前端渲染 < 1 ms

### P7 · E2E + bundle（2–3 d）

- **P7a**：`automatic-test/test.py` 改造
- **P7b**：手动测试清单（Archon 回连、HTTP listener、AI tool、屏幕 UDP、payload 构建）
- **P7c**：Tauri bundle 打包，测体积 ≤80 MB
- 验收：E2E 全绿；bundle 体积达标

### P8 · 分层重构收尾（1–2 d）

- **P8a**：检查反向依赖，修掉
- **P8b**：`services/` 层薄壳补齐
- **P8c**：删 `teamserver/` 整目录，workspace members 移除
- 验收：`cargo check --workspace` 通过；无反向依赖

---

## 5. 依赖图

```
P0 ─► P1 ─► P2 ─► P3 ─► P4 ─┬─► P6 ─┐
                             │       │
                             └─► P5 ─┴─► P7 ─► P8
```

关键路径：P0→P1→P2→P3→P4→P6→P7→P8。P5 可与 P6 并行。

---

## 6. 风险登记

| ID | 风险 | 概率 | 影响 | 缓解 |
|---|---|---|---|---|
| R1 | `events.rs` 拆分时漏搬 EventBus 方法 | 中 | 高 | 拆分前跑 `cargo test -p red-cell` 拿基线 |
| R2 | `dispatch/` 整体搬 import 风暴 | 高 | 中 | 分批搬：先 mod + dispatcher，再子命令 |
| R3 | AI tools 改 `Arc<Core>` 循环依赖 | 中 | 高 | AiRuntime 字段在 `Core::boot` 末尾注入 tool core 引用（延迟 set） |
| R4 | Tauri bundle 超 80 MB | 中 | 中 | PyO3 砍后已省 30 MB；payload_builder 不打包 mingw-w64 |
| R5 | `screen_udp` Windows 不稳 | 低 | 中 | P3d 本机测；不行退回 TCP loopback 不暴露端口 |
| R6 | 前端改动量大（fetch → invoke） | 高 | 中 | 分批改页面：sessions/listeners → AI 聊天 → screen |
| R7 | 删 teamserver/ 后旧 E2E 全挂 | 高 | 低 | P7a 一次性改 test.py，旧测试归档 `automatic-test/legacy/` |
| R8 | SQLite schema 漂移 | 低 | 中 | schema 不动，只换连接方式 |
| R9 | 测试瘦身过猛导致回归 | 中 | 中 | 每砍一批测试跑剩余测试；E2E P7 兜底 |

---

## 7. 回滚策略

1. git tag：P0 完成打 `v1-stable`（当前 main HEAD `515aa4e`）。
2. 每个 P 阶段打 tag：`v2-p1`...`v2-p7`。
3. 数据库不迁移，agent payload 不重编，v1 编的 payload v2 照回连。
4. `teamserver/` 目录 P8 之前不删，P2 只砍文件不删目录。

---

## 8. 测试策略

### 8.1 每层测试（瘦身后）

| 层 | 测试 | 覆盖率目标 |
|---|---|---|
| L2 Infra | database CRUD + EventBus 扇出 | ≥70% |
| L3 Domain | AgentRegistry / ListenerManager HTTP 生命周期 | ≥60% |
| L4 Services | core.method() 端到端 | ≥50% |
| L1 Edge | Archon payload 回连 | ≥60% |
| L5 UI | 关键页面组件测试 | 100% |

### 8.2 E2E 流程（P7 验收）

```
1. 启动 SmartLink.exe（一个进程）
2. 编 Archon payload，指向 edge 端口
3. 运行 payload，agent 回连
4. 前端 sessions 页看到 agent，<100 ms
5. 前端创建 HTTP listener
6. AI 聊天输入「在 agent xxx 上执行 whoami」
7. AI tool 调 core.agents.exec(xxx, "whoami")
8. 前端 AI 窗口流式输出 token，显示命令输出
9. 前端拉屏幕截图（UDP）
10. 关闭 SmartLink.exe，所有 tokio task 优雅退出
```

### 8.3 Windows 测试注意

- `cargo test` 必须加 `-- --test-threads=1`。
- 禁止 `cargo check --workspace`，用 `cargo check -p <crate>`。

---

## 9. 验收标准

### 9.1 功能

- [ ] SmartLink.exe 单进程启动，netstat 只看到 HTTP listener 端口
- [ ] Archon HTTP 回连成功，checkin < 100 ms 到前端
- [ ] HTTP listener 创建 / 启动 / 停止全通
- [ ] Payload 构建（mingw-w64 + nasm）成功
- [ ] AI 聊天流式输出；AI tool 调 agent_exec 真实执行命令
- [ ] 屏幕截图 UDP 拉流 30 fps
- [ ] Socket pivot（SOCKS）通

### 9.2 体积

- [ ] Tauri bundle ≤ 80 MB
- [ ] 启动内存 ≤ 200 MB

### 9.3 代码

- [ ] 无 client/ client-cli/ teamserver/api/ teamserver/auth/ teamserver/websocket/ teamserver/plugins/ teamserver/dns/ teamserver/smb/ agent_events.rs normalize.rs 残留
- [ ] 无 loopback HTTP（reqwest 只在 edge outbound）
- [ ] 无 FromRef impl
- [ ] 注释 ≥30% 中文，无魔数，无 `unwrap()`（非测试）
- [ ] `cargo clippy --workspace` 无 warning

### 9.4 文档

- [ ] PLAN-V2-COMPLETE.md 落盘
- [ ] ARCH-V2-RUSTDESK.md 落盘
- [ ] docs/setup.md 更新为单进程启动
- [ ] docs/test-plan.md 更新为 v2 E2E

---

## 10. 工期汇总表

| 阶段 | 工时（工作日） | 累计 | 依赖 |
|---|---|---|---|
| P0 文档与骨架 | 0.5 | 0.5 | — |
| P1 搬 L2 Infra + preflight 简化 | 3–4 | 3.5–4.5 | P0 |
| P2 砍 REST/auth/ws/pyo3/DNS/SMB/agent_events/normalize | 2 | 5.5–6.5 | P1 |
| P3 edge crate | 1–2 | 6.5–8.5 | P2 |
| P4 Tauri commands 桥 | 2 | 8.5–10.5 | P3 |
| P5 AI 整树搬入（砍 tools） | 2–3 | 10.5–13.5 | P4 |
| P6 EventBus→emit | 1 | 11.5–14.5 | P4 |
| P7 E2E + bundle | 2–3 | 13.5–17.5 | P5, P6 |
| P8 分层收尾 | 1–2 | 14.5–19.5 | P7 |
| **合计** | **14.5–19.5 d** | | |

> 单人全职约 **3–4 周**交付 v2.0。P5 与 P6 并行可压到 **14–18 工作日**。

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
4. 删 `database/operators.rs`
5. 跑 `cargo test -p smartlink-core --lib -- --test-threads=1`
6. 完成后打 tag `v2-p1`，commit + push

**Beads 任务**：`red-cell-c2-ja2nq`（P1 立 core crate）推进到 closed，开始 `red-cell-c2-gwd7l`（P2 砍 REST/auth/ws/DNS/SMB/agent_events/normalize）。

---

**本计划到此结束。下一会话直接从 P1a 开始搬 database/，不再讨论架构。**
