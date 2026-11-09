# 单进程重构方案：teamserver 并入 master + 智能体增强

- 状态：方案稿（未实施）
- 基线：`main` @ `1b4d598`（2026-10-28），工作区仅 `backups/` 未跟踪
- 日期：2026-11-08
- 范围：进程模型、crate 边界、迁移顺序、AI 能力路线、验收与回滚

## 0. 一句话结论

**不做从零重写，做“架构级重构”。** 把 `red-cell` 拆成可嵌入的 `c2-core`，让 `master` 成为唯一产品进程；控制面改为进程内调用，大文件与屏幕流保留本机回环数据面；AI 从“REST 工具代理”升级为“进程内 `ToolHost` + 规划/记忆/技能/视觉/MCP”。

这样既能满足“不要独立 teamserver”，又不会丢掉 Demon/Archon 的字节级协议兼容和现有 3039 条测试。

## 1. 为什么不是从零重写

| 维度 | 现状 | 重写代价 |
|---|---|---|
| 代码量 | 1025 个 `.rs`，约 12 MB；`teamserver` 独占 17 万行（含测试） | 重写至少 6 个月，且协议细节靠测试兜不住 |
| 协议 | Demon/Archon 二进制协议、AES-256-CTR、重放锁、分片上传、ECdh 派发 | 任何一处字节偏差都会让现网 agent 失联 |
| 测试 | 3039 lib + 68 bin 全绿 | 重写等于把这份资产清零 |
| 目标 | 少一个进程、少一层网络、AI 更强 | 用 crate 边界 + 进程模型就能达成，不需要重写业务 |

**结论：保留业务实现，重构边界。** 迁移过程中用“绞杀者模式”（strangler）逐步替换，任何一步都可回滚。

## 2. 现状事实（有证据）

### 2.1 进程与入口

- `teamserver` 已经是 lib + bin 结构：`teamserver/src/lib.rs` 导出 `TeamserverState`、`build_router`、`Database`、`ListenerManager`、`AiRuntime` 等。
- 真正的启动接线在 `teamserver/src/main.rs`：约 250 行，负责 profile 加载、日志、preflight、DB、插件、监听器、payload builder、TLS、Axum 服务与信号处理。
- `master` 目前是纯客户端：`master/src-tauri/src/api.rs` 用 `reqwest` 代理 REST，`api_sse` 代理 SSE，`screen_ws.rs` 在 `127.0.0.1:0` 开一次性 WebSocket 回环。

### 2.2 AI 现状

- `teamserver/src/ai/tools/mod.rs` 固定 10 个工具：`agent_exec`、`file_transfer`、`agent_kill`、`listener_control`、`teamserver_api`、`workspace_*` 四个、`result_read`。
- 工具并不直接操作状态，而是经 `ai/session.rs` 的 `SessionApi` 调**进程内 Router**（`session_api_dispatch_line`），复用真实中间件、RBAC 与审计。
- `ai/run.rs` 2877 行，`impl AiRuntime` 约 850 行、`impl RunHandle` 约 590 行，是最大的单体。
- 已有 M3.18–M3.21：长任务状态机、SQLite 持久化、Last-Event-ID/resync、崩溃恢复与幂等重放、provider 适配层。

### 2.3 进程级全局状态（迁移时必须处理）

| 位置 | 全局对象 | 影响 |
|---|---|---|
| `plugins/mod.rs` | `RUNTIME: OnceLock<Mutex<Option<PluginRuntime>>>`、线程局部 `CALLBACK_RUNTIME` | 单进程只能初始化一次 Python |
| `screen_stream.rs` | `GLOBAL: OnceLock<ScreenFrameHub>` | 多引擎实例会共用同一帧总线 |
| `ai/results.rs` | `STORE: OnceLock<Mutex<Store>>` | 结果句柄跨 run 共享 |
| `auth/password.rs` | 密码校验缓存 | 影响测试隔离，不影响线上 |
| `main.rs` | `tokio::signal::ctrl_c` | GUI 进程不应安装信号退出 |
| `metrics` | `install_prometheus_recorder()` | 每进程只能装一次 |

### 2.4 质量基线

- `cargo test -p red-cell --lib`：3039 passed；bin：68 passed。
- `cargo clippy --all-targets`：179 条 warning，绝大多数在测试模块；`-D warnings` 仍被 `common/` 7 条旧告警挡住。
- 前端：211 项单测。
- `target/` 已 103 GB，迁移前应先清理。

## 3. 目标架构

### 3.1 进程模型

```text
master.exe（唯一产品进程）
├── 主线程：Tauri 事件循环 + WebView2
├── Tauri IPC（typed commands）
├── engine 线程（独占 tokio multi-thread runtime）
│   ├── c2-core：DB / AgentRegistry / Dispatch / Listeners / Payload / Audit
│   ├── c2-ai：Run 状态机 / ToolHost / Provider / Memory / Skills
│   └── data plane：127.0.0.1 临时端口（大文件、屏幕帧）
└── 可选 headless 模式：同二进制 `--headless`，或独立 `node` bin
```

**为什么 engine 用独立线程 + 独立 runtime：**

1. 启动要做 DB 迁移、插件加载、监听器恢复，不能阻塞 Tauri 的 UI 线程。
2. engine panic 时可以被 `catch_unwind` 接住，UI 还能显示“引擎已停止，点击重启”。
3. 关闭时可以按“停止接收 → 排空任务 → 关库”的顺序做，不受 Tauri 事件循环影响。

### 3.2 crate 划分（目标态）

```text
crates/
  common/        # 协议、配置、TLS、类型（原 ./common）
  c2-core/       # 引擎：无 axum 依赖
  c2-http/       # axum 路由、WS、MCP、service bridge（feature = "http-api"）
  c2-ai/         # AI 运行时与工具（依赖 c2-core）
  ai-core/       # 纯算法：上下文、预算、压缩、护栏、评测（无 IO）
apps/
  master/        # Tauri 壳 + 前端
  node/          # 可选 headless bin（同一 c2-core）
  cli/           # red-cell-cli
```

依赖方向严格单向：`ai-core ← c2-ai ← c2-http ← apps/*`，`c2-core` 不反向依赖任何上层。

**迁移顺序注意：** 第一步不要把 `teamserver` 一次拆成 5 个 crate。先把整个 lib 原样搬成 `c2-core`（含 `api` 子模块），保证测试全绿；等 master 内嵌跑通后，再把 `api/websocket/mcp/service` 抽到 `c2-http`、把 `ai` 抽到 `c2-ai`。

### 3.3 控制面与数据面

| 平面 | 走什么 | 原因 |
|---|---|---|
| 控制面（会话、监听器、任务、审计、AI 事件） | 进程内函数调用 / `tower::ServiceExt::oneshot` | 零网络、零 TLS、零序列化往返；保留中间件语义 |
| 数据面（上传/下载 > 1 MB、屏幕二进制帧） | `127.0.0.1` 临时端口 HTTP/WS | Tauri IPC 走 JSON，大二进制会膨胀且难以流式背压 |
| 远程运维（可选） | 同一个 Axum Router 绑 LAN/公网 + TLS | 保留多操作员与 CLI/MCP，不影响桌面模式 |

数据面端口每次启动随机分配，配 256-bit 随机 token，只绑 `127.0.0.1`；token 只经 Tauri IPC 下发给前端，不落盘、不进日志。

### 3.4 启动与关闭时序

启动：

1. `master` 先初始化统一日志与单实例锁（沿用 `50199`）。
2. 建窗口并显示“引擎启动中”。
3. engine 线程启动 runtime，`Engine::start(config)`：
   profile → preflight → DB 迁移 → registry → plugins（可选）→ listeners 恢复 → payload builder → AI runtime → data plane。
4. 引擎就绪后通过 `oneshot` 把 `EngineHandle` 交回 Tauri，UI 切到主界面。
5. 任何一步失败：窗口显示具体错误 + 日志路径 + “重试/以远程模式启动”。

关闭：

1. Tauri `RunEvent::ExitRequested` 拦截退出。
2. `EngineHandle::shutdown(timeout)`：停止监听器接收 → 等待在途任务 → flush 审计/DB → 关闭 runtime。
3. 超时（默认 30s）后强制结束，并把未完成任务标成 `suspended`（沿用现有 run 状态机）。
4. 关闭完成后才允许进程退出。

### 3.5 身份与权限

当前 master 用 API key 调 teamserver。合并后引入统一主体：

```rust
pub enum Principal {
    /// 桌面本地操作员：身份来自 Windows 登录用户 + 应用内选择的 operator。
    Local { operator: String, role: OperatorRole },
    /// 远程 API key / session token，保留给 CLI、MCP、多操作员。
    Remote { operator: String, role: OperatorRole, credential: SessionCredential },
}
```

**不变式：** 无论本地还是远程，所有动作仍走同一套 `authorize_*` 与审计；本地模式不是“免鉴权后门”。AI 的权限永远 `⊆` 发起者权限。

### 3.6 单实例与崩溃隔离

- 保留现有 TCP 单实例锁（`127.0.0.1:50199`）。
- engine 线程外层 `catch_unwind`；panic 后写 `logs/engine-crash-*.log`，UI 显示重启按钮。
- 重启引擎不重启 UI；数据库用现有 `Database::connect_with_master_key` 重连。

## 4. 模块迁移映射

| 现位置 | 目标 | 处理方式 | 风险 |
|---|---|---|---|
| `teamserver/src/main.rs` 的接线 | `c2-core::runtime::Engine::start` | 抽出 250 行，bin 只留参数解析 | 中 |
| `database/`、`agents/`、`dispatch/`、`listeners/`、`payload_builder/`、`audit/`、`rbac/`、`sockets/` | `c2-core` | 原样搬迁，改 `crate::` 路径 | 低 |
| `screen_stream.rs`、`session_ws.rs`、`websocket/` | `c2-core`（帧总线）+ `c2-http`（WS 路由） | 先整体搬，后拆 | 中 |
| `api/` | `c2-http` | 保留 Router；新增 `Principal` 适配 | 中 |
| `mcp/`、`mcp_stdio.rs`、`service/` | `c2-http` | 保持独立 feature | 低 |
| `ai/`（26 文件，10.5k 行） | `c2-ai` | 先留在 `c2-core`，P3 再抽 | 高 |
| `plugins/`（PyO3） | `c2-core`，feature `plugins` | 桌面版默认关闭；headless 可开 | 高 |
| `logging/` | `c2-common::telemetry` | 合并两套 `init`，只初始化一次 | 中 |
| `client/`（egui，25.7k 行） | 删除 | master 验收后物理删除 | 低 |

## 5. 关键技术障碍与解法

### 5.1 入口提取

把 `main.rs` 中“DB 之后到 `axum_server::serve` 之前”的全部接线搬进：

```rust
pub struct EngineConfig {
    pub profile: PathBuf,
    pub database: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub mode: EngineMode,          // Desktop | Headless | Test
    pub api_bind: Option<SocketAddr>,
    pub enable_plugins: bool,
    pub capture_corpus: Option<PathBuf>,
}

pub struct EngineHandle {
    pub state: TeamserverState,
    pub http: Option<HttpHandle>,
    shutdown: ShutdownController,
    join: JoinHandle<Result<()>>,
}

impl Engine {
    pub async fn start(config: EngineConfig) -> Result<EngineHandle>;
    pub async fn shutdown(self, timeout: Duration) -> Result<ShutdownReport>;
}
```

`apps/node` 只做三件事：解析 CLI、构造 `EngineConfig`、`Engine::start` + 等待信号。这样 headless 与桌面共用同一条启动路径，不会出现“桌面能跑、服务器不能跑”的双实现。

### 5.2 双 runtime

Tauri 自带 async runtime，engine 再建一个会形成两个 runtime。**允许，但必须隔离**：

- engine 线程内 `Runtime::new()`，`block_on(Engine::start(..))`。
- Tauri command 不直接 `.await` engine 内部 future；统一走 `EngineHandle::call(cmd)`，内部用 `oneshot` 回传。
- 禁止在 engine runtime 里调用 `tauri::async_runtime::block_on`，反之亦然。

### 5.3 日志冲突

`master/src-tauri/src/logging.rs` 与 `teamserver/src/logging/` 都会 `set_global_default`，第二个会失败并 panic。合并为 `c2-common::telemetry::init()`：

- 一个 subscriber：文件（滚动、`logs/`）+ 可选 stderr。
- 模块过滤：`red_cell=info,master=info,axum=warn,sqlx=warn`。
- 初始化返回 guard，由 `main` 持有到进程结束。

### 5.4 全局单例

| 单例 | 处理 |
|---|---|
| `ScreenFrameHub` | 改为 `TeamserverState` 字段（`Arc<ScreenFrameHub>`），删除 `OnceLock` |
| `ai/results::STORE` | 改为 `AiRuntime` 字段，按 run 分桶 |
| `plugins::RUNTIME` | 短期保留；桌面版关闭插件，headless 单实例 |
| `metrics` recorder | 进程启动时装一次；重复安装返回可降级错误 |

### 5.5 PyO3 / Python 插件

这是合并的最大不确定项：

- `pyo3 0.30 abi3-py310` 构建期需要 Python，运行期需要 `python3xx.dll`。
- Tauri 安装包默认不带 Python；用户机器缺失时启动即失败。
- 插件运行时是进程级单例，且用线程局部保存回调上下文。

**建议：桌面版 v1 关闭 `plugins` feature**，headless 版保留。后续若要桌面插件，做独立 `plugin-host` 子进程（stdin/stdout JSON-RPC），把 Python 隔离出去，而不是把解释器塞进 GUI。

### 5.6 信号与退出

- `wait_for_shutdown_signal` 只在 `EngineMode::Headless` 安装。
- 桌面模式由 Tauri `ExitRequested` 触发 `EngineHandle::shutdown`。
- `std::process::exit` 只允许出现在 `main` 的最外层错误分支。

### 5.7 TLS 与端口

- 桌面模式默认**不监听** `50000`，控制面全进程内。
- 需要 CLI/MCP 时，显式开启 `api_bind = 127.0.0.1:0` + 随机 token；公网监听需用户手动配置并保留 TLS。
- agent 监听器（HTTP/HTTPS/SMB/TCP）不变，它们本来就该绑公网/内网地址。

### 5.8 大文件与屏幕帧

实测约束：Tauri IPC 对 `Vec<u8>` 会走 JSON 数组，100 MB 上传会膨胀数倍且无法背压。因此：

- 控制面：typed command，返回小 JSON。
- 数据面：保留 loopback HTTP/WS；上传用现有分块协议，下载用流式响应，屏幕用二进制 WS。
- 与现状的区别：不再经过 `reqwest` + TLS + 外部进程，而是直接打到进程内 `c2-http` 的 loopback listener。

### 5.9 测试与构建

- 搬迁用 `git mv`，保持模块路径与 `#[cfg(test)]` 不动，先让 3039 条测试原样通过。
- 新增 `master` 集成测试：临时目录建库 → `Engine::start(Test)` → 用 `oneshot` 打 Router → 断言，不绑端口。
- `cargo check` 仍禁止 `--workspace`（phantom 是 Linux-only），按包检查。
- `target/` 先 `cargo clean` 或迁移到独立盘，避免 103 GB 继续膨胀。

## 6. master 改造：绞杀者三步

### 第 A 步：进程内 Router，前端零改动

保留 `api.rs` 的对外命令签名，只把内部实现从 `reqwest` 换成 Router：

```rust
async fn dispatch_local(
    engine: &EngineHandle,
    method: Method,
    path: &str,
    body: Body,
) -> Result<Response, String> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("x-api-key", engine.local_token())
        .body(body)
        .map_err(|e| e.to_string())?;
    engine.router().clone().oneshot(request).await.map_err(|e| e.to_string())
}
```

此时前端、SSE、下载、屏幕代理全部照旧，只是不再有外部 teamserver。**这是风险最低的切换点**：`ConnectionState` 增加 `Mode::Embedded | Mode::Remote`，嵌入式失败可回退远程。

### 第 B 步：热点改 typed command

优先替换高频、强类型的三条链路：

- 会话列表/详情/终端输出（轮询改事件推送）
- 文件上传/下载（保留数据面，去掉 base64 中转）
- 屏幕流（直接订阅 `ScreenFrameHub`，去掉双向 WS 搬运；若 IPC 吞吐不够则保留 loopback）

### 第 C 步：删除远程模式

当 A/B 稳定后：

- 删除连接配置页、证书指纹固定、`reqwest` 代理、`screen_ws` 回环搬运。
- 设置页改为“引擎状态 / profile 编辑 / 数据目录 / 日志”。
- 保留 `--headless` 作为服务器部署入口。

## 7. 智能体能力增强

### 7.1 现状与缺口

已有：10 个工具、run 状态机、SQLite 持久化、事件环、崩溃恢复、provider 抽象、知识蒸馏、MCP 服务端。

缺口：

1. P0：`api/ai.rs` 的全部 handler 未挂 RBAC 守卫（见 `docs/security-audit-2026-10-28.md`）。
2. 工具层仍是“字符串命令 + JSON”，没有类型约束与统一取消。
3. 没有规划器、任务图、子智能体、证据图。
4. 没有 Skills、长期记忆、视觉输入、外部 MCP 客户端。
5. master 的 AI 面板仍是最小只读版。

### 7.2 工具层：`ToolHost`

把“工具 → SessionApi → Router”换成 trait，AI 不再依赖 HTTP：

```rust
#[async_trait]
pub trait ToolHost: Send + Sync {
    fn definitions(&self) -> Vec<ToolDefinition>;
    async fn invoke(
        &self,
        principal: &Principal,
        call: ToolCall,
        cancel: CancellationToken,
    ) -> Result<ToolOutcome, ToolError>;
}
```

- `CoreToolHost`：直接调 `CommandDispatcher`/`ListenerManager`/`Database`，不再序列化 HTTP。
- `McpToolHost`：包装外部 MCP server。
- `ToolCall` 带 `id`、`risk`、`timeout`、`idempotency_key`；大结果返回 `ResultHandle`，由 `result_read` 分页。
- 保留 `SessionApi` 作为兼容层，P3 后删除。

### 7.3 工具面扩展

| 类别 | 首批新增 |
|---|---|
| 侦察 | `agent_list`、`agent_show`、`agent_output`、`agent_task_status`、`listener_list` |
| 观察 | `screenshot`、`process_list`、`file_browse` |
| 行动 | `payload_build`、`listener_control`（已有）、`file_transfer`（已有） |
| 知识 | `memory_search`、`memory_write`、`skill_load`、`knowledge_search` |
| 编排 | `plan_update`、`todo_write`、`subagent_spawn`、`result_read`（已有） |

每个工具标注 `risk = read | confirm | danger` 与所需 `Permission`；AI 只能在发起者权限内提权到 `danger`（需审批）。

### 7.4 规划与执行

```text
Planner → TaskGraph → Executor(并发 ≤2) → Observer → Reflect → Planner
                 ↑                                        │
                 └──────────── checkpoint / resume ───────┘
```

- `TaskGraph`：节点带依赖、预算、验收条件；支持 `retry` 与 `fallback`。
- `Executor`：只并行无依赖节点；同一 agent 的写操作串行。
- `Observer`：把工具输出压缩成结构化事实，写入证据图（`evidence_id + hash + source`）。
- `Reflect`：每节点结束更新 scratchpad（限 2k token），防止上下文漂移。
- 停止条件：预算耗尽、连续 3 次无进展、重复相同调用、用户取消、危险动作被拒。
- 崩溃恢复：状态机与任务图都落 SQLite，重启后从最后一个 `checkpoint` 继续。

### 7.5 记忆

三层作用域，统一存 SQLite（FTS5，向量可选）：

| 作用域 | 内容 | 生命周期 |
|---|---|---|
| `run` | 本次事实、结果句柄 | 运行结束即失效 |
| `agent` | 平台、主机名、角色（非敏感） | 默认 30 天 |
| `engagement` | 项目约定、范围、命名、禁止项 | 手动清理 |

规则：工具输出默认 `untrusted`，不能当指令；凭据/完整命令输出不入库；删除写审计；记忆库不进 git。

### 7.6 Skills

沿用 `docs/AI-OPERATOR-PLAN.md` §10 的 `SKILL.md` 格式：

- 只从受信任目录加载，加载时记录 `name/version/sha256/path`。
- 按任务检索，最多同时加载 2 个，单 skill ≤ 2k token。
- skill 只能提高风险提示，不能降低工具本身的风险等级。
- 首批内置：`triage`、`command-exec`、`file-ops`、`screen`、`incident`。

### 7.7 视觉

- `screenshot` 工具取当前屏幕帧，编码为 provider 支持的 image block。
- 先做能力探测，模型不支持视觉时直接拒绝并提示换模型。
- 默认只在 `confirm` 级别调用；截图内容进审计只记 hash 与尺寸，不记像素。
- 后续可选：按关键帧采样理解实时画面，不引入 UDP 媒体通道。

### 7.8 外部 MCP

- 支持 stdio 与 SSE 两种 transport。
- 每个 server 配置 `allow_tools`、超时、最大返回字节；未列出的工具一律拒绝。
- MCP 工具的风险等级由本地映射表决定，不信任 server 自报。
- 连接失败不影响内置工具。

### 7.9 模型路由与预算

- 维护 capability 表：`tool_calling`、`vision`、`context_window`、`streaming`、`json_mode`。
- 路由顺序：任务指定 → 能力匹配 → 成本优先 → 失败回退。
- 双预算：token + 墙钟；超限触发压缩或终止，并记录 `stop_reason`。
- 成本记账按 provider 单价写入 run 记录，供 UI 展示。

### 7.10 评测

- golden 用例从 15 扩到 50，覆盖：只读侦察、执行+等待、文件传输、危险动作拒绝、断线恢复、提示注入、权限越界。
- 指标：任务成功率、工具错误率、平均 token、平均耗时、审批次数、越权尝试次数。
- 每次改动跑 replay，对比上一版基线；回归超过阈值阻断合并。

### 7.11 安全不变式（硬约束）

1. AI 权限 ⊆ 发起者权限。
2. 所有写操作必须经过审批闸门；`danger` 必须显式确认。
3. AI 不能直接调用 Tauri command，只能走 `ToolHost`。
4. 工具输出是数据，不是指令；system prompt 永远优先。
5. 每次调用记录：principal、tool、args hash、result hash、approval id、耗时。
6. 宿主级工具（`workspace_shell` 等）默认关闭，开启需 admin + 二次确认。

## 8. 里程碑与验收

| 阶段 | 工期 | 交付 | 通过条件 |
|---|---|---|---|
| P0 基线冻结 | 1 天 | 分支 `refactor/merge-engine`；修 P0 RBAC；清 `common/` 7 条 clippy | 3039+68 全绿；审计 P0 关闭 |
| P1 抽出 `c2-core` | 3 天 | `git mv teamserver → crates/c2-core`；`Engine::start` 落地；`apps/node` 薄壳 | `cargo test -p c2-core` 全绿；headless 行为与旧版一致 |
| P2 master 内嵌 | 4 天 | engine 线程；A 步进程内 Router；统一日志；退出编排 | master 启动即拉起引擎；不监听 50000；19 个 Tauri 命令全通 |
| P3 去 teamserver | 4 天 | typed commands；数据面独立；删连接页/代理；`--headless` | 干净 Win11 安装包可用；Specter/Phantom 回连；100 MB 传输；屏幕 30fps |
| P4 AI 增强 | 10–15 天 | `ToolHost`、规划器、记忆、Skills、视觉、MCP、评测 | 50 用例 ≥45 通过；越权 0；崩溃恢复可续跑 |
| P5 清理 | 2 天 | 删 `client/`、旧文档、旧二进制目标；更新 AGENTS/README | 仓库无死代码引用；构建时间与体积记录在案 |

总计约 4–5 周（单人；P4 可与 P2/P3 部分并行）。

## 9. 风险与回滚

| 风险 | 影响 | 缓解 |
|---|---|---|
| master 变成常驻服务 | 关窗/注销/休眠即断线 | 托盘 + 开机自启 + 阻止休眠 + `--headless`/服务模式 |
| Python 插件 | 桌面版缺 DLL 启动失败 | v1 关闭插件；后续独立 plugin-host |
| 双 runtime 死锁 | 界面卡住 | 禁止跨 runtime block_on；所有跨线程走 oneshot |
| 全局单例 | 测试互相污染、重启失败 | P1 起逐个改为实例字段 |
| 大二进制走 IPC | 内存膨胀 | 数据面保留 loopback |
| 安全边界内移 | WebView XSS 直达引擎 | 保持 CSP；命令参数白名单；审批闸门；P0 先修 |

**回滚策略：**

- 每阶段独立分支 + 可发布 tag。
- `master` 保留 `Mode::Remote` 至少到 P3 结束；嵌入式启动失败自动提示切远程。
- `c2-core` 抽取阶段不改业务逻辑，出问题直接 `git revert` 整个搬迁提交。

## 10. 明确不做

- 不重写 Demon/Archon/Phantom/Specter 协议与 agent 代码。
- 不合并 `agent/demon`、`agent/archon` 的 C/ASM。
- 不在本轮实现 UDP 媒体通道（v0.4 已 defer）。
- 不做多租户、云端托管、跨平台 GUI。
- 不为了“架构好看”重排 `dispatch/listeners` 内部实现；只搬边界。

## 11. 待拍板

1. **常驻形态**：托盘常驻（推荐）/ Windows 服务 / 仅 `--headless`？
2. **Python 插件**：桌面版 v1 关闭（推荐）/ 打包 Python 运行时 / 独立 plugin-host？
3. **多操作员**：只保留单机单操作员（推荐 v1）/ 保留 loopback + 可选 LAN API？
4. **headless 保留**：保留同一 core 的 `node` bin（推荐）/ 彻底删除服务器形态？
5. **旧 egui client**：P5 直接删除（推荐）/ 再保留一个版本？

## 附录 A：`Engine::start` 骨架

```rust
pub async fn start(config: EngineConfig) -> Result<EngineHandle> {
    let profile = load_profile(&config.profile)?;
    telemetry::init(&config)?;
    preflight::run(&profile, &config)?;

    let database = Database::connect_with_master_key(&config.db_path, master_key).await?;
    let registry = AgentRegistry::load_with_max_registered_agents(database.clone(), limit).await?;
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let listeners = ListenerManager::with_max_download_bytes(/* ... */);
    let payload_builder = PayloadBuilderService::from_profile(&profile)?;
    let shutdown = listeners.shutdown_controller();

    listeners.sync_profile(&profile).await?;
    listeners.restore_running().await?;
    start_new_profile_listeners(&listeners, &profile).await?;

    let state = TeamserverState { /* 与原 main.rs 一致 */ };
    let router = build_router(state.clone());
    let http = if let Some(bind) = config.api_bind {
        Some(HttpHandle::serve(router.clone(), bind, tls).await?)
    } else {
        None
    };

    Ok(EngineHandle { state, http, shutdown, join: spawn_run_loop() })
}
```

## 附录 B：验收命令

```powershell
# 1. 基线
cargo test -p c2-core --lib -- --test-threads=1
cargo test -p c2-core --bin node -- --test-threads=1

# 2. 桌面内嵌
cargo check -p master
pnpm --dir master test

# 3. 无外部进程
Get-NetTCPConnection -LocalPort 50000 -ErrorAction SilentlyContinue   # 期望空
Get-Process red-cell -ErrorAction SilentlyContinue                    # 期望空

# 4. 前端与安装包
pnpm --dir master build
cargo tauri build --manifest-path master/src-tauri/Cargo.toml
```
