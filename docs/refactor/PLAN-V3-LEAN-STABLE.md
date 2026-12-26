# SmartLink v3「短、小、快、稳」分阶段重构设计文档

> 状态：设计定稿（2026-12-26）  
> 范围：主控单进程（`SmartLink.exe` = `master` + `app` + `core` + `edge` + `common` + `ai-core`）、前端（`master/src`）、三端可控 Agent（`Specter` / `Archon` / `Phantom`）与自动化回归（`automatic-test`）。  
> 红线：**`agent/demon/` 已废除并永久冻结，严禁修改其下任何文件。**

---

## 0. 目标与设计原则

一句话原则：**去掉 v1 多用户 Teamserver 的全部历史包袱，压缩加密/压缩/分发层，让系统达到「短、小、快、稳」。**

| 维度 | 核心含义 | 可量化目标 |
| --- | --- | --- |
| **短** | 代码短、调用链短、抽象层薄 | 干掉伪 REST JSON 绕圈与 `OperatorMessage` 信封；主控端净删 ≥1.5 万行死代码与历史胶水；前端清掉 6,315 行历史 CSS 中的冗余块 |
| **小** | 二进制小、依赖图小、内存占用小 | 踢掉 `aws-lc-rs` / `utoipa` / `axum/ws` / 重复依赖；`SmartLink.exe` 27 MB → **≤18–20 MB**；`specter.exe` 4.1 MB 裁剪 release 日志与冗余绑定；Archon 保持 C/ASM 极小体量 |
| **快** | 编译快、冷启动快、首帧快、IPC 轻 | 拆开 12 万行 `core` 巨石，单模块增量编译提速 **3–5×**；`AiPanel` 懒加载移出 164 KB `vendor-markdown`；KCP 解耦后首次首帧从 4.7s 压向 **<500ms**；AI token IPC 减半 |
| **稳** | 零泄漏、不黑屏、弱网不断、停机净 | DXGI 运行期零帧自动降级 WGC/GDI；零生产 `unbounded_channel`；所有后台任务接入统一停机取消树；SQLite 冷表滚动裁剪；30 分钟长跑 RSS/句柄无单调上涨 |

### 不可突破的硬约束
1. **单进程单用户**：`SmartLink.exe` 保持 Tauri WebView + 同进程 Rust Core + 同 Tokio runtime；零内部 HTTP/WS，不引入登录、operator、RBAC、团队审计、限流、Python 插件或独立 CLI。
2. **Agent 冻结边界**：`agent/demon/` 永不改动；Windows 由 **Archon（极简轻量 C/ASM）** + **Specter（全功能 Rust）** 高低搭配；Linux 由 **Phantom（Rust）** 承担。
3. **增量可验证交付**：遵循 [CLAUDE.md](../../CLAUDE.md) 的 Large Task Policy——一次提交只落地一个逻辑模块，**禁止同一提交既搬文件又改行为**，每步必须通过 `cargo fmt` → `cargo clippy` → 裸 `cargo check`（禁止 `--workspace`）→ `cargo test -p <crate> --lib -- --test-threads=1`。

---

## 1. 现状基线与待闭环清单

### 1.1 代码与产物实测基线（2026-12-26）

| 模块 / 产物 | 实测规模 | 核心问题 |
| --- | --- | --- |
| `target/release/SmartLink.exe` | **27 MB**（停留在 `13d01ed`） | 滞后于近期 UI 与弱网修复；内嵌 `aws-lc-rs` + `ring` 双加密、`utoipa`、`axum/ws`、release `devtools` |
| `target/x86_64-pc-windows-msvc/release/specter.exe` | **4.1 MB** | 同时依赖 `windows` + `windows-sys`；release 未裁 `tracing` 低级别日志；754 处 `unsafe`/FFI 缺统一句柄 RAII |
| `core` (`smartlink-core`) | **360 文件 / 120,454 行** | 超级巨石：吞并了 `dispatch`(3.45 万)、`ai`(2.73 万)、`remote`(1.19 万)、`payload_builder`(1.16 万)、`database`(8,000)、`sockets`(3,508) |
| `common` (`red-cell-common`) | **99 文件 / 27,469 行** | 含 2,816 行 v1 `operator` 信封、1,655 行 HCL `config`、prod 默认启用 `utoipa` 与 `corpus` 测试语料 |
| `app` / `edge` / `master/src-tauri` | 9,602 / 8,816 / 6,712 行 | `app::core::dispatch` 做 JSON 字符串二次分发；`edge` 携带 `axum/ws`、`utoipa`；`master` 挂有前端 0 调用的死命令 |
| `master/src`（前端） | 53,186 行 / 1.6 MB 产包 | 6,315 行手写 CSS 与 Tailwind 混血；`FileBrowser`(1,058 行) 与 `SftpBrowser`(938 行) 重复；`AiPanel` 静态拖入 `vendor-markdown` |
| `Cargo.lock` 重复依赖 | `hashbrown` ×4、`windows-sys`/`toml`/`getrandom`/`bitflags` ×3、`webpki-roots`/`aes-gcm`/`windows`/`time` ×2 | 双份 Mozilla 根证书表、双份 AES/AEAD、双份 Win32 绑定 |

### 1.2 本会话明确遗留的未完成事项（全部纳入本计划）

以下事项均已在本会话中确认但尚未闭环，全部编入第 3 节对应阶段：
1. **DXGI 运行期零帧卡死**：实机复现 `AcquireNextFrame` 持续返回 `WAIT_TIMEOUT`（同刻 WGC 正常出帧），当前仅在初始化失败时降级，缺少运行期看门狗自动回落 WGC/GDI（→ **Phase 2**）。
2. **任务栏图标未同步**：[master/src-tauri/icons/](../../master/src-tauri/icons/) 里的 `.ico` / `.png` 仍为旧版深蓝双环，未同步新渐变链环 Logo（→ **Phase 0**）。
3. **Release 产物过期**：`target/release/SmartLink.exe` 停留在 `13d01ed`，不含工作台收层、损伤链路修复、快捷键、新 UI 视觉优化（→ **Phase 0**）。
4. **纯 IPv6 E2E 回归缺失**：IPv6 代码已合入（`8226af2`），但缺少 `[::1]` 回连 + IPv6 屏幕 UDP 推流的自动化黑盒场景（[app_boot.py](../../automatic-test/lib/app_boot.py) 仍固定 `0.0.0.0`）（→ **Phase 4**）。
5. **M1 10 分钟损伤链路正式归档**：场景 37 当前验证 20 秒 200ms RTT + 3% 丢包（稳态 57.37 fps），尚未跑满 10 分钟并归档 `stats.md` 与资源趋势基线（→ **Phase 5**）。
6. **Specter 残留单测与 KCP 已知限制**：修复 `token_find_returns_success_with_token_list` 与 `memfile_disk_append_failure_drops_entry` 两个环境/偶发单测，收口 `pump_kcp` 判死链直接清空 `kcp_outbox` 的限制（→ **Phase 2**）。
7. **Linux Phantom 对齐**：修复 `init_handshake_with_retry` 有限重试（改无限退避），补齐 IPv6 元数据与 `2590` 屏幕流（→ **Phase 4**）。
8. **前端体验债**：深色主题（Dark Mode）、`FileBrowser` 与 `SftpBrowser` 合并、手写 `icons.tsx` 收口（→ **Phase 5**）。

> **已核实做完、不再重复折腾的项**：前端 `visibilitychange` 不可见暂停轮询（`useServerStatus`/`useSessions`/`useListeners`/`usePayloads`/`useTerminal` 已做）、`SshTerminal`/`RdpCanvas`/`SftpPane` 与 5 主路由 `React.lazy`、WebGL `webglcontextlost`/`restored` 恢复、SQLite WAL + `busy_timeout` + 启动 `VACUUM` + `ts_payload_builds` 256 MiB 裁剪。

---

## 2. 三大专项极简架构设计

### 2.1 彻底清除 Teamserver 历史残骸

v1 时代为了多操作员远程连 HTTP/WebSocket Teamserver 设计的机制，在单进程桌面里全部是负资产，按以下清单彻底拔除：

| 类别 | 现状残留 | 精简目标 |
| --- | --- | --- |
| **HTTP / OpenAPI 残骸** | `common/Cargo.toml` 的 `schema = ["dep:utoipa"]` 默认进 `server`；`edge/Cargo.toml` 启用 `utoipa/axum_extras`、`axum/ws`；`edge/src/api_error.rs` | 全仓删除 `utoipa` 依赖与 `#[derive(ToSchema)]`；`axum` 关闭 `ws` 特性；`edge` 只留纯 Agent HTTP(S) 回调监听 |
| **测试语料入生产** | `common/Cargo.toml` 的 `server` 特性默认包含 `corpus`（`common/src/corpus.rs`，16.7 KB） | `corpus` 迁入 `test-utils` / `#[cfg(test)]`，生产构建零编译 |
| **多操作员信封** | `common/src/operator/`（2,816 行 WS 协议信封 + 编解码）+ 全仓 865 处 `operator`、36 处 `rbac`/`Role`/`Permission` | 替换为紧凑的进程内 `AppEvent` 枚举，去掉信封序列化与 `master/src-tauri/src/events.rs` 的解包拍平层 |
| **HCL Profile 过渡壳** | `common/src/config/`（1,655 行）仍保留 `Operators`、`Api.RateLimitPerMinute`、`Teamserver`、`Demon` 块 | 配置单一来源收口至 SQLite `ts_settings` + 少量环境变量；`common/src/config/` 瘦身为纯数据结构（或仅保留测试夹具需要的最小子集） |
| **伪 REST 分发层** | `Tauri Command` → 手拼 `serde_json::Map` + `"listener.list"` 字符串 → `app::core::dispatch`（9,602 行）再反序列化 → `Core` | `Core` 直接暴露强类型 Service trait/struct；Tauri 命令与 AI 工具均为薄适配层直调强类型方法，删掉字符串路由与双重 JSON 编解码 |
| **死命令与双轨模块** | `generate_handler!` 挂着前端 0 调用的 `socks_*`（4 个）、`rportfwd_*`（4 个）；`app/src/core/dispatch/credentials.rs`；废弃的 `core/src/ai/knowledge.rs`（1,117 行）+ `commands/knowledge.rs` + `knowledge.css`（254 行） | 删除无前端调用的 Tauri 命令注册（AI 若需代理能力仅在 AI tool 侧保留）；完成旧知识表一次性迁移后下线 `knowledge` 双轨，只留 `memory` 单轨 |
| **数据库死表与命名** | 每次新建库仍建 `ts_runtime_operators`、`ts_agent_groups`、`ts_operator_group_access`、`ts_listener_allowed_operators`、`ts_ai_chat_sessions`(v1)、`ts_ai_knowledge`；核心错误类型仍叫 `TeamserverError`（311 处 `teamserver` 残留） | 新增清理迁移删除不再引用的多用户/RBAC 死表（保留老库升级兼容）；统一重命名 `TeamserverError` → `CoreError`（按大任务规则独立纯机械提交） |

---

### 2.2 加密与压缩极简设计

原则：**全仓只保留一套 TLS 密码后端、一套 Agent 通信加密协议，不引入多余压缩栈。**

#### 加密极简
1. **TLS / X.509 / SSH / RDP 统一用 `ring`，彻底拔除 `aws-lc-rs`**：
   - 现状：`reqwest`、`russh`、`ironrdp-tls`、`specter`、`phantom` 全部已经使用 `ring`；唯有 [common/Cargo.toml:33](../../common/Cargo.toml:33) 的 `rcgen` 启用了 `aws_lc_rs` 且 [common/src/tls.rs](../../common/src/tls.rs) 安装了 `aws_lc_rs` 默认 provider（以及 `axum-server/tls-rustls` 可能间接带入），白白拖进 ~1.5 MB 代码/常量表与重型 C 编译单元。
   - 目标：`rcgen` 改用 `features = ["pem", "crypto", "ring"]`，`axum-server` 改用 `tls-rustls-no-provider`（或直接用 `tokio-rustls` 轻量封装），`common::tls::install_default_crypto_provider()` 统一安装 `rustls::crypto::ring::default_provider()`，从依赖树中彻底消灭 `aws-lc-rs` / `aws-lc-sys`。
2. **对称与密钥派生去重**：
   - 将 `common` / `core` 直接依赖的 `aes-gcm`（0.10）升级对齐到与 `russh` 共享的 `0.11`（或统一单一代次），消灭 `Cargo.lock` 中双份 `aes`、`aes-gcm`、`aead`、`webpki-roots`（每份 `webpki-roots` 均含完整 Mozilla 根证书静态表）。
3. **Agent 通信加密去双轨**：
   - 保留 **X25519 ECDH + HKDF-SHA256 + AES-256-CTR（带严格单调序号与 nonce 防重放）** 作为三端（Archon C / Specter Rust / Phantom Rust）唯一推荐基线；
   - `legacy_mode` / `legacy_loop.rs` 标记为废弃，仅在明确需要兼容旧存量时保留只读开关，新监听与新建载荷默认强制 ECDH，不再为 legacy 新增任何代码；
   - 数据库敏感列加密继续使用单一 `AES-256-GCM` + `zeroize`，密钥只存主密钥派生环，不再重复造封装。

#### 压缩极简
- **核心原则：零冗余压缩层，绝不叠两层压缩。**
  1. 屏幕流已经是硬件/软件 **H.264 压缩码流**，再做通用压缩只耗 CPU 不省流量；
  2. Agent HTTP/UDP/KCP 协议层**不引入** `zstd` / `lz4` / `brotli` / `gzip` 通用压缩库（零二进制增量、零解压炸弹 DoS 面、零压缩侧信道风险）；
  3. 评估关闭 [core/Cargo.toml:58](../../core/Cargo.toml:58) 中 `russh` 的 `flate2` 特性（SSH 交互终端默认无需 zlib 压缩），进一步剥离 `flate2` / `miniz_oxide` 传递依赖；
  4. 只有 AI 上下文摘要仍保留纯文本裁剪逻辑（`ai-core::compress`，无二进制压缩依赖）。

---

### 2.3 架构重组与实时传输解耦

#### A. 目标 Crate 拓扑（拆巨石、合薄壳）

当前 `core` 12 万行过胖而 `app`/`edge` 过碎，重组为 **职责清晰、低耦合、高并发编译** 的 6 层结构：

```
master (Tauri 壳 + 薄 commands + 前端 dist)
  └── smartlink-core (装配 Core + Agent 注册/协议/派发 + SQLite + HTTP Listener + 屏幕 UDP/KCP)
        ├── smartlink-ai       (合并 ai-core + core/src/ai，约 3 万行，独立编译)
        ├── smartlink-remote   (core/src/remote：SSH/SFTP + RDP，约 1.2 万行，独立编译)
        ├── smartlink-payload  (core/src/payload_builder，约 1.1 万行，独立编译)
        └── smartlink-common   (仅留：线协议 + 统一加密/TLS + 屏幕 FEC/KCP + 共享领域模型)
```

- **收益**：
  - 砍掉薄壳中转层 `app`（启动装配回收到 `smartlink-core::boot`，伪 REST `app::core::dispatch` 彻底消失）；`edge`（仅 HTTP listener）合并进 `smartlink-core::listener` 或保持纯传输极简 crate；
  - 修改 AI、SSH/RDP 或前端 Tauri 命令不再触发 12 万行核心重编；
  - `master/src-tauri` 彻底禁止直触 SQLite，全部走 `Core` 强类型 Service。

#### B. 传输面解耦：KCP 独立于屏幕推流
- **现状痛点**：KCP lane 寄生在 `2590` 屏幕推流 UDP socket 上，导致“不开屏幕就没有实时通道”——首次打开桌面必等 HTTP 5 秒休眠（实测首帧 4.7s），大文件下载也受限。
- **目标**：UDP/KCP 升级为 Agent 的**独立按需实时数据面**（ECDH 握手后即可按需建链或空闲休眠 60s 自动收回），多路复用 4 条通道：`ScreenFrame`、`ScreenInput(2600)`、`FileTransfer(2515/2530)`、`ControlWake`。
  - 首次点开桌面：通过实时控制通道或短唤醒立即触发采集，首帧压到 **<500ms**；
  - 屏幕仍支持关闭后 30 秒管线保温（二次打开 ~150ms）。

#### C. 三端 Agent 清晰分工（不动 `agent/demon/`）

| Agent | 语言与定位 | 优化重心 |
| --- | --- | --- |
| **Archon**（可改） | Windows 极简轻量载荷（C/ASM） | 保持极小体积与低依赖，剥离历史 Demon 冗余命名/死分支；强化协议边界校验、单例保护、共享 BOF 生态与纯净 ECDH 稳定回连 |
| **Specter** | Windows 全功能载荷（Rust） | 专注长稳与高性能：DXGI 运行期零帧自动降级 WGC/GDI；关键 Win32 句柄（`HANDLE`/`HDC`/`HBITMAP`/COM）统一 RAII Guard；release 启用 `tracing/release_max_level_warn` 裁剪日志字符串；清理 `windows`/`windows-sys` 重叠 |
| **Phantom** | Linux 载荷（Rust） | 修复 `init_handshake_with_retry` 有限重试（改指数退避无限重连）；对齐 IPv6 元数据上报与 `2590` 屏幕流/KCP 通道 |
| **Demon** | 已废除 | **冻结只读，零修改** |

---

## 3. 分阶段实施路线（Phase 0 → Phase 5）

> 每个阶段都可拆成若干 ≤300–500 非空行的独立提交；每一步完成均保证编译、单测、黑盒回归全绿，随时可发布。

### Phase 0 · 立刻止血与本会话收尾（1–2 天，零架构风险）
- **目标**：先收口本会话遗留的发布项与最容易触发 OOM/卡顿的 4 个单点。
- **改动清单**：
  1. **无界内存止血**：[core/src/ai/agent_loop.rs:645](../../core/src/ai/agent_loop.rs:645) 与 [core/src/payload_builder/compiler.rs:86](../../core/src/payload_builder/compiler.rs:86) 改有界 `mpsc::channel`；`compiler.rs` 的 `stderr_lines` 限制最大保留行数（如 500 行滚动缓冲）。
  2. **AI 流式 IPC 减半**：[master/src-tauri/src/commands/ai/token_bridge.rs:71-78](../../master/src-tauri/src/commands/ai/token_bridge.rs:71-78) 取消 `TextDelta` 在 `agent:event` 与 `ai:token` 上的双发，改为单通道 + 16–32ms 文本合批；`Status`/`ToolCall`/`Done`/`Error` 立即直发。
  3. **首屏减负**：[master/src/App.tsx:11](../../master/src/App.tsx:11) 把默认收起的 `AiPanel` 改为 `React.lazy`，使 `vendor-markdown`（164 KB）只在用户展开 AI 面板时加载。
  4. **构建开关清理与发版收尾**：[master/src-tauri/Cargo.toml:17,35](../../master/src-tauri/Cargo.toml:17) 去掉桌面无用的 `staticlib`/`cdylib`，把 `tauri/devtools` 移至可选 `devtools` feature（release 默认关闭）；同步 [master/src-tauri/icons/](../../master/src-tauri/icons/) 为新渐变链环 Logo；重新构建并验收最新 `target/release/SmartLink.exe`。
- **退出标准**：前端单测 + `tsc` + `vite build` + `cargo check` + `core`/`master` 单测全过；场景 37 & 38 通过；`SmartLink.exe` release 体积可见下降且任务栏图标与界面一致。

---

### Phase 1 · 拔除 Teamserver 残骸与依赖树瘦身（2–3 天）
- **目标**：清掉所有已无消费方的 v1 Teamserver 依赖、死命令、死模块与双加密后端。
- **改动清单**：
  1. **砍加密双后端与压缩冗余**：`common/Cargo.toml` 的 `rcgen` 切 `ring`、`common/src/tls.rs` 切 `ring` provider、`edge/Cargo.toml` 核验 `axum-server` 不拉 `aws-lc-rs`；评估关闭 `russh/flate2`；验证 `cargo tree -i aws-lc-rs` 为空。
  2. **砍 OpenAPI / WS / 生产语料**：移除全仓 `utoipa` 依赖与 `#[derive(ToSchema)]`；`edge/Cargo.toml` 去掉 `axum/ws` 与多余 prod `tempfile`；`common/src/corpus.rs` 移入 `test-utils`。
  3. **清重复依赖版本**：对齐 `aes-gcm`/`aes`/`aead`、`webpki-roots`、`windows-sys`、`time`、`thiserror` 等版本，尽量压低 `cargo tree -d` 重复数；`agent/specter/Cargo.toml` 开启 `tracing/release_max_level_warn`。
  4. **清死命令与双轨模块**：移除 `master/src-tauri` 中前端 0 调用的 `socks_*`/`rportfwd_*` 命令注册与 `app/src/core/dispatch/credentials.rs`；在确保旧知识已自动迁入 `ts_ai_memory` 后，下线 `core/src/ai/knowledge.rs`（1,117 行）、`commands/knowledge.rs`、`master/src/styles/knowledge.css`（254 行）及对应前端死封装。
  5. **数据库死表清理迁移**：新增幂等迁移清理 v1 多用户死表（`ts_runtime_operators`、`ts_agent_groups`、`ts_operator_group_access`、`ts_listener_allowed_operators`、`ts_ai_chat_sessions` v1）；清理启动日志里过时的 `Demon` 默认措辞。
- **退出标准**：`cargo tree -i aws-lc-rs` 与 `cargo tree -i utoipa` 均零命中；`SmartLink.exe` 与 `specter.exe` release 体积实测记录对比；全量单元测试与黑盒回归通过。

---

### Phase 2 · 运行期稳定性硬防线（2–3 天）
- **目标**：封死实机黑屏、退出占端口、长跑膨库与偶发 panic/测试抖动四类核心稳定性风险。
- **改动清单**：
  1. **DXGI 运行期零帧看门狗**：在 `agent/specter/src/screen/stream/` 增加运行期零帧超时检测（例如连续 3 秒仅收到 `NoChange` 且尚未产出首帧，或活跃推流期异常零帧），自动平滑降级到 WGC/GDI 并在会话恢复事件后允许回切 DXGI；附单测与真机验证。
  2. **结构化并发与优雅停机**：为 `core` 中所有游离 `tokio::spawn`（`ssh_pty`、`sockets`、`upload_session`、`screen_udp::ingest`、`ai::run`）接入统一的 `CancellationToken` / 任务追踪器，停机按「停监听 → 取消任务 → 有界等待（≤3s）→ WAL checkpoint → 释放端口」执行。
  3. **SQLite 冷表滚动裁剪**：为 `ts_audit_log`、`ts_agent_responses`、`ts_ai_run_events` 增加可配置上限（默认按保留天数 + 最大行数，如 30 天 / 50,000 行），启动期异步执行 + 定期维护。
  4. **编译防线与已知缺陷清理**：逐步在非测试代码收紧 `clippy::expect_used`；修掉 `pump_kcp` 判死链直接清空 `kcp_outbox` 的限制；修复 `specter` 已知的 2 个环境/偶发单测（`token_find`、`memfile_disk_append_failure_drops_entry`）。
- **退出标准**：重复启停 `SmartLink.exe` 20 次零端口占用失败；DXGI 模拟持续 `WAIT_TIMEOUT` 可在 4 秒内自动降级出帧；`cargo test -p specter --lib -- --test-threads=1` 零失败。

---

### Phase 3 · 架构重塑：干掉伪 REST、拆开 12 万行 `core`（4–6 天）
- **目标**：消除历史架构债，让后续开发“改一处、编一处、看一眼就懂”。
- **改动清单**（严格按“先机械搬移、后改逻辑”分提交）：
  1. **事件模型去 `OperatorMessage`**：用极简内部 `AppEvent` 取代 [common/src/operator/](../../common/src/operator/)（2,816 行）线协议信封，[master/src-tauri/src/events.rs](../../master/src-tauri/src/events.rs) 直接按类型转发。
  2. **强类型 Service 取代伪 REST**：`Core` 按业务域暴露强类型方法（`listeners` / `agents` / `payloads` / `loot` / `remote` / `ai`），逐域把 `master/src-tauri/src/commands/*` 改为直调强类型 Service（同步收口此前 L5 直查 SQLite 的 `commands/ai_settings.rs`、`commands/remote.rs`）；待全部迁移完毕后删除 `app/src/core/dispatch/`（9,602 行）字符串路由层。
  3. **拆分 12 万行 `core` 巨石**：
     - 合并 `ai-core` + `core/src/ai` → 独立 crate `smartlink-ai`；
     - 拆出 `core/src/remote` → 独立 crate `smartlink-remote`；
     - 拆出 `core/src/payload_builder` → 独立 crate `smartlink-payload`；
     - 合并薄壳 `app` 装配逻辑，清理剩余 `TeamserverError` → `CoreError` 与 `common/src/config/` 历史 HCL 残留。
- **退出标准**：修改 `smartlink-ai` 或 `master/src-tauri` 增量编译时间较重构前下降 ≥60%；`master/src-tauri` 零直接 SQLite 查询；全仓单测与黑盒回归全绿。

---

### Phase 4 · 传输面升维与三端 Agent 对齐（4–5 天）
- **目标**：打通首次首帧瓶颈、纯 IPv6 闭环与三端 Agent 一致体验（绝不触碰 `agent/demon/`）。
- **改动清单**：
  1. **UDP/KCP 与屏幕推流解耦**：把 Agent 侧 UDP/KCP 独立为通用实时传输通道，不依赖 2590 推流即可承载键鼠输入、文件传输与快速推流唤醒；首次打开桌面不再干等 5 秒 HTTP 休眠。
  2. **纯 IPv6 黑盒 E2E**：改造 [app_boot.py](../../automatic-test/lib/app_boot.py)（支持 `host_bind` 参数）与 [agent_checkin.py](../../automatic-test/lib/agent_checkin.py)（IPv6 自动补方括号），新增纯 `[::1]` 回连 + IPv6 屏幕 UDP 自动化场景。
  3. **Specter Win32 句柄 RAII 化**：按子模块（优先 `screen/`、`dispatch/`、`token/`）将裸 `HANDLE`/`HDC`/`HBITMAP`/`VirtualAlloc` 封装为 `Drop` 守卫，消除错误早退路径句柄泄漏。
  4. **Archon 轻量化独立收口（C/ASM）**：保持极小体积与低依赖，清理无用 Demon 历史宏与边界隐患，稳定共享 BOF 生态与 ECDH 回连。
  5. **Phantom（Linux）补齐**：`init_handshake_with_retry` 改指数退避无限重连；补齐 IPv6 元数据上报与 `2590` 屏幕流通道。
- **退出标准**：纯 `[::1]` E2E 场景通过；首次打开桌面首帧（默认 5s HTTP 休眠下）实测大幅下降；Phantom 弱网/重启服务端可自动恢复上线。

---

### Phase 5 · 前端彻底去债与长跑衰老门禁（3–4 天）
- **目标**：消除前端最大重复代码与样式冲突，并用长跑压测锁定「稳」的底线。
- **改动清单**：
  1. **文件管理器二合一**：把 [FileBrowser.tsx](../../master/src/pages/files/FileBrowser.tsx)（1,058 行）与 [SftpBrowser.tsx](../../master/src/pages/remote/sftp/SftpBrowser.tsx)（938 行）合并为「统一视图组件 + Agent FS / SFTP 双适配器」。
  2. **图标与 CSS 收口**：[icons.tsx](../../master/src/components/icons.tsx)（494 行）收敛为仅保留品牌图标（`IconBrandMark` / `IconAi`），全站统一 `lucide-react`；按页清理 6,315 行历史 CSS 中的冗余样式与重复覆盖。
  3. **深色主题（Dark Mode）**：基于 [tokens.css](../../master/src/styles/tokens.css) 补充深色语义 token 与设置页「浅色 / 深色 / 跟随系统」切换。
  4. **长跑衰老压测与 M1 正式验收**：
     - 在 `automatic-test/` 新增 30 分钟长跑压测脚本（持续推流 + 反复开关视图/断链），每分钟记录 **RSS 内存、Windows 句柄数、GDI/USER 对象数、SQLite 体积、帧率**，单调上涨即判定失败；
     - 跑通 10 分钟 200ms RTT + 3% 丢包 M1 正式验收并归档 `stats.md`。
- **退出标准**：前端 `node --experimental-strip-types --test "src/**/*.test.ts"`、`tsc --noEmit`、`vite build` 与场景 38 全过；30 分钟长跑曲线平稳无泄漏；10 分钟 M1 报告归档 PASS。

---

## 4. 总验收仪表盘（重构前后对照口径）

| 指标 | 重构前基线 | 目标口径 | 验证手段 |
| --- | --- | --- | --- |
| `SmartLink.exe` (release) | 27 MB | **≤ 20 MB** | `ls -lh target/release/SmartLink.exe` |
| `aws-lc-rs` / `utoipa` / `axum/ws` | 全部编入生产 | **0 命中** | `cargo tree -i aws-lc-rs` / `utoipa` |
| `core` 单 crate 代码量 | 120,454 行 | **≤ 65,000 行**（其余拆出独立 crate） | `wc -l` |
| 生产 `unbounded_channel` | 2 处 | **0 处** | `rg unbounded_channel core/src master/src-tauri/src` |
| 前端 0 调用 Tauri 死命令 | ≥ 8 个 | **0 个** | 交叉扫描 `generate_handler!` 与 `master/src` |
| 首次首帧延迟（5s 默认休眠） | ~4,736 ms | **< 500 ms**（KCP 唤醒后） | 场景 38 实测 |
| 损伤链路（200ms RTT + 3% 丢包） | 20s 57.37 fps | **10 分钟 ≥ 20 fps、丢帧率 ≤ 5%、0 PeerDead** | `screen_udp_acceptance.py` |
| 30 分钟长跑资源趋势 | 未量化 | **RSS / 句柄 / GDI 无单调上涨** | Soak test 报告 |

---

## 5. 执行纪律（每步提交必过）

1. **先量再动，拆搬分离**：结构搬移（如拆 crate、删死文件、重命名 `TeamserverError`）单独成提交，不夹带行为修改；
2. **标准验证链**（每次代码提交前必跑）：
   - Rust：`cargo fmt` → `cargo clippy` → 裸 `cargo check`（严禁 `--workspace`）→ `cargo test -p <crate> --lib -- --test-threads=1`；
   - 前端：`cd master && node --experimental-strip-types --test "src/**/*.test.ts" && node node_modules/typescript/bin/tsc --noEmit && node node_modules/vite/bin/vite.js build`；
   - 黑盒：涉及屏幕/传输/UI 必跑场景 37 / 38。
3. **收尾同步**：每完成一个子模块立即 `git commit` → `git pull --rebase` → `git push`，并在本文档勾选对应阶段进度，不在本地积压未推变更。
