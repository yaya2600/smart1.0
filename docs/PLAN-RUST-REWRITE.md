# SmartLink v0.3 重写方案：以 Red-Cell-C2 为基座（Rust + Tauri）

> 2026-10-19 起草。上游基座：WoodenshoeNL/Red-Cell-C2（Rust 重写 Havoc，GPL-3.0-only）。
> 本方案取代 `ROADMAP-v0.2.md` 的技术栈选型部分；ROADMAP 的协议/传输/媒体通道设计继续有效。
> 前置事实：基座已 clone 到 `D:\claude\Red-Cell-C2`，Windows 编译与测试已打通
> （payload_builder 132 通过、client 90 通过、cli 714 通过）。

## 0. 一句话定位

不从头写：把 Red-Cell-C2 复制到 `D:\claude\smart1.0` 作为代码基座，UI 用 Tauri + React 替换 egui，
对接基座独立的 teamserver（不合并，2026-10-19 拍板）；UDP 媒体通道、可靠 lane、smartsr 中转暂缓（2026-10-19 拍板，列入 v0.4 backlog）。

## 1. 基座与 ROADMAP 阶段的映射（哪些白拿、哪些要改、哪些要新建）

| ROADMAP 阶段 | Red-Cell 基座现状 | 结论 |
|---|---|---|
| S1 删除清单（KCP/打洞/插件DLL） | 基座本就是 Havoc 对齐体系，无这些历史包袱 | 白拿 |
| S2 C2 协议（帧+23命令） | Demon wire format 已完整实现并测试 | 白拿，**放弃 ROADMAP §3 自造 TLV** |
| S3 HTTP/HTTPS Listener | axum 0.8 + rustls + fake404 + 限速 + profile 校验已实现 | 白拿 |
| S4 加密（AES+HKDF+PSK） | AES-256-CTR + HKDF(InitSecret) 已实现 | 与 ROADMAP §4 的 GCM 冲突，裁决见 §3 |
| S5 UDP 媒体通道 | **基座没有** | ⏸ 暂缓（2026-10-19 拍板），列入 v0.4 |
| S6 可靠 lane（NACK+CRC32） | **基座没有** | ⏸ 暂缓（2026-10-19 拍板），列入 v0.4 |
| S7 A 类命令 | Demon/Archon/Specter 命令集已实现 | 补差即可 |
| S8 BOF/COFF | Specter coffeeldr + VEH 崩溃隔离已实现 | 白拿 |
| S9 隐匿层 | sleep_obf/cronos + 间接 syscall 已实现 | 白拿，按 ROADMAP §7 验收 |
| S10 smartsr 中转 | 基座没有 | ⏸ 暂缓（依赖 UDP 通道），列入 v0.4 |

结论：ROADMAP 估算的 ~10,400 行里，约六成由基座直接提供；暂缓 UDP 通道后，当前实际新增工作量 = master UI（Tauri 客户端）一项；
其余能力（协议/加密/命令/BOF/隐匿/存储）基座全部现成。

## 2. 目标架构

```
                ┌────────────────────────────────────────────┐
                │  master（Tauri 2 + React/TS，替换 egui）      │
                │  四视图：会话表 / 交互终端 / 文件浏览 / 截图   │
                │  REST + WebSocket 连接 teamserver             │
                └───────────────┬────────────────────────────┘
                                │
                ┌───────────────▼────────────────────────────┐
                │  teamserver（独立进程 red-cell，原样不动）    │
                │  HTTP/HTTPS 控制面 + UDP 媒体面 Listener      │
                └───────────────┬────────────────────────────┘
                                │ Demon 协议（agent 主动外连）
              ┌─────────────────┴──────────┐    ┌──────────────┐
              │ Specter(Win) / Phantom(Linux)│   │ smartsr(Rust) │
              │ + UDP 媒体通道（新增）        │    │ 仅中转透传    │
              └────────────────────────────┘    └──────────────┘
```

crate 布局沿用基座 workspace：`common` / `teamserver`（独立进程，保持原样）/ `master`（新，Tauri UI 客户端）/
`client-cli`（保留）/ `agent`（Specter/Phantom/Archon/Demon）。

## 3. 关键裁决（基座现状 vs ROADMAP v0.2）

| # | 冲突点 | 裁决 | 理由 |
|---|---|---|---|
| 1 | master 二合一 vs 独立 teamserver | **不合并（用户 2026-10-19 拍板）：teamserver 保持独立进程（基座 `red-cell` bin 原样），master 是 Tauri UI 客户端，经 REST + WebSocket 连接** | 与 Havoc/基座原生架构一致零改造；UI 与服务端解耦；teamserver 天然支持无头部署 |
| 2 | UI：balloonui DUI | **Tauri 2 + React + TS 替换 egui client**（用户已定） | ROADMAP §13#3 的"沿用 DUI"随 C++ 方案一起作废 |
| 3 | 协议：自造 TLV vs Demon 协议 | **跟基座（Demon wire format）** | 基座已实现+测试；换协议等于丢掉整个 agent 生态 |
| 4 | 加密：GCM(§4) vs CTR(基座) | **v0.2 跟基座 CTR；GCM 列为 v0.3 协议升级项** | CTR→GCM 需改 Demon 加密层全链路，风险大收益小（CTR+HKDF 已满足保密性，完整性靠 UDP CRC32/TCP TLS） |
| 5 | 存储：内存表(§9.5) vs SQLite(基座) | **跟基座（sqlx SQLite，23 migrations）** | UI 改读库/REST 比"UI 直读内存表"更稳，且审计/回放白拿 |
| 6 | BOF 跨平台 | **Win 用基座 Specter（COFF+VEH）；Linux Phantom 原生命令，不写 ELF BOF loader** | 与交接决策一致；Linux ELF loader 推迟 |
| 7 | Python 3.15 + PyO3 | **维持已配置方案**（pyo3 0.30.1 + `PYO3_PYTHON`） | 已打通，测试全绿 |
| 9 | UDP 媒体通道（ROADMAP §5.3 核心增量） | **暂缓（用户 2026-10-19 拍板）：当前版本不做 UDP 通道 / 可靠 lane / smartsr，列入 v0.4 backlog** | 先以最小架构交付 UI 闭环；基座 HTTP(S) 控制面已覆盖全部命令交互 |
| 8 | 许可证 | **fork 衍生分发必须继续 GPLv3**（硬约束，基座 GPL-3.0-only） | 待用户最终确认；不分发/自用不受影响 |

## 4. 阶段计划（R0–R7）与验收标准

| 阶段 | 内容 | 验收标准 |
|---|---|---|
| **R0 落位** | robocopy 复制基座到 `D:\claude\smart1.0`（排除 `target/`、`target_codex/`、`.local-lib/`、`.python-lib/`，共省 55GB）；**合并两份 AGENTS.md**（见 §5）；git remote 保留 upstream | 基线复跑：`cargo test -p red-cell --lib payload_builder::tests -- --test-threads=1` 全绿（132 通过） |
| **R1 master UI** | 新建 `master/` Tauri 2 + React/TS 应用；对接 teamserver REST（utoipa OpenAPI 已有）+ WebSocket 事件流；四视图 + 设置页；egui `client/` 标记废弃后删除 | UI 登录 → 会话表出 agent → 下发命令看结果 → 文件浏览/截图可用 |
| **R2 ⏸ 暂缓→v0.4** UDP 媒体通道（不可靠 lane） | `UdpChannelMux` + FEC(K=8, M=1..4 自适应) + 组/消息超时 + `UdpKeepaliveLoop`(10s)；双端：teamserver listener + agent transport（按 ROADMAP §5.3/§5.4 Rust 重写） | 屏幕流经 UDP 通道端到端跑通；10s 保活下 NAT 映射不失效 |
| **R3 ⏸ 暂缓→v0.4** 可靠 lane | NACK 控制帧 + 缺口位图 + 发送端重发窗口(8 条≈8MB) + 盲重发兜底 + 文件级 CRC32；可靠模式超时放宽（组2s/消息5s/≤5轮） | 30% 人工丢包下大文件完整率 100%；重传轮次有上限（ROADMAP S6 标准） |
| **R4 命令补全 + 文件切换** | FS/SHELL/TRANSFER/MEM_FILE 补齐；文件传输从 HTTP chunked 临时方案切到可靠 lane | 四视图全部接通真实数据 |
| **R5 跨平台** | Win=Specter（基座）；Linux=Phantom 原生命令闭环 | 两平台 agent 上线 + 命令闭环 |
| **R6 ⏸ 暂缓→v0.4** smartsr 中转 | Rust 新写 UDP 透传服务（复用 `UdpChannelMux` 的帧解析） | 内网 agent 经中转上线，媒体帧透传无损（ROADMAP S10） |
| **R7 隐匿加固 + 收尾** | 按 ROADMAP §7 验收基座隐匿能力；日志规范验收（INFO 级可复盘完整请求路径）；CI 脚本化（本机跑，不用 GitHub Actions，遵基座 CI Policy） | 休眠时进程内存无明文特征；审计链完整 |

## 5. AGENTS.md 合并方案（用户已拍板：合并为一份）

合并后放 `D:\claude\smart1.0\AGENTS.md`，结构：

| 来源 | 保留/改造 | 内容 |
|---|---|---|
| Red-Cell AGENTS.md | 原样保留 | CI Policy（禁 GitHub Actions）、client-cli 设计规范、beads 工作流、Landing the Plane |
| Red-Cell AGENTS.md | 改造 | Architecture Decisions 表（Client UI 改 Tauri+React；新增 UDP 媒体通道、master 库化两条） |
| smart1.0 AGENTS.md | 保留（改写为 Rust 语境） | 代码规范：中文注释≥30%、禁魔数（`constexpr`→`const`）、enum 逐条中文注释、语句体独立成行、命名通俗自解释、**§10 日志规范整段保留**（输出格式对齐 spdlog 的落盘约定直接迁移到 `tracing`/`log` facade） |
| smart1.0 AGENTS.md | 保留 | 测试规范（先测后写、证据规则）、交互规范（通俗用语）、UI Toast 三色规约（映射为前端 token：info绿/warn黄/error红，仍禁第4色） |
| smart1.0 AGENTS.md | 删除 | C++ 专属：m_ 前缀、C++20 统一、ATL/WTL、balloonui、libsodium Gotchas、CMake Build Flags |
| 新增 | — | Build/Tests：`cargo build` / `cargo test -p <crate> -- --test-threads=1`；Tauri/React 约定；UDP 通道指向本方案 §4 R2/R3 |

## 6. R0 复制操作细则

```powershell
robocopy D:\claude\Red-Cell-C2 D:\claude\smart1.0 /E `
  /XD target target_codex .local-lib .python-lib `
  /XF out.txt /NFL /NDL /NP
```

- 保留：`.git`（完整历史）、`.cargo`（Windows/MSVC 配置，含 PYO3_PYTHON）、`.beads`（issue 库）、`.config`、`docs/`（14 篇基座文档与 smart1.0/docs 无同名冲突）
- 冲突处理：AGENTS.md 按本方案 §5 合并（两份都读，产出新版）；`pic/`、`out.txt` 留在 smart1.0 不动
- 复制后首次验证：`cargo test -p red-cell --lib payload_builder::tests -- --test-threads=1`

## 7. 待拍板（阻塞 R0 之后的项）

| 项 | 建议 |
|---|---|
| GPLv3 最终确认 | 接受（硬约束，无替代项） |
| Tauri 前端组件库 | shadcn/ui + Tailwind（可完全自持样式，Toast 三色 token 直接映射） |
| master 与 teamserver 关系 | ✅ 已定（2026-10-19）：**不合并**，teamserver 独立进程原样，master 为 Tauri UI 客户端 |
| R1 期间 egui client 的处理 | 标记 deprecated 一个阶段后物理删除 |
| UDP 媒体通道/可靠 lane/smartsr | ✅ 已定（2026-10-19）：暂缓，列入 v0.4 backlog |
