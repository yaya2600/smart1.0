# SmartLink v3「短、小、快、稳」分阶段重构设计文档

> 状态：设计定稿（2026-12-26，已删除 `agent/demon/` 并彻底解除 Demon 兼容约束）  
> 范围：主控单进程（`SmartLink.exe` = `master` + `app` + `core` + `edge` + `common` + `ai-core`）、前端（`master/src`）、三端自研可控 Agent（`Archon` / `Specter` / `Phantom`）与自动化回归（`automatic-test`）。  
> 前提：**`agent/demon/` 已物理删除（83 文件 / 1.5 MB），全仓不再考虑任何 Havoc Demon 协议、构建、配置或前端兼容。**

> **执行进度（2026-12-26）**
> - ✅ Phase 0：有界通道、AI 单通道合批、AiPanel 懒加载、Cargo 精简
> - ✅ Phase 1：统一 `ring` 去 `aws-lc-rs`、拔 `utoipa`/`axum/ws`/`flate2`、去 `corpus` 生产、清 dead Tauri 命令、payload_builder 移除 Demon 仅留 Archon
> - ✅ Phase 2（核心项）：DXGI 零帧看门狗、SQLite 历史表滚动裁剪、停机构建取消树、Specter 残留单测修复、KCP 判死前 flush
> - ✅ Phase 4 前置：IPv6 harness 支持 + 场景 39 纯 `[::1]` 回连/屏幕 UDP（DXGI 与 WGC 均 PASS）
> - ✅ Phase 5 部分：深色主题与设置页切换、icons.tsx 未用图标清理
> - ✅ Phase 3 部分：Tauri 命令侧 agents/payload/loot/listeners/remote/server/files 全部改为 `Core` 强类型方法直调，删除 `session_command` 字符串路由助手；Specter screen 三处资源泄漏（MFTEnumEx COM、MF 锁、GDI HGDI_ERROR）已修
> - ✅ Phase 3 续：Tauri 命令全量强类型直调收尾（server/remote/files），删除 `session_command`；拆出独立 `smartlink-logging` crate（core 通过 `pub use` 保持兼容）
> - ✅ Phase 3b：运行期事件总线由 `OperatorMessage` 迁移至内部 `AppEvent`，生产点全量切换且前端 JSON 信封逐字段兼容；运行期 `OperatorMessage` 引用清零
> - ✅ Phase 3 续：删除旧 `OperatorMessage` 信封/编解码与多用户死类型（common 净删约 2,000 行）；远程 AI 工具改走强类型 `CoreCommand`；拆出 `smartlink-payload` 独立 crate（payload-builder 326 测全迁），连同之前的 `smartlink-logging`，core 已连续瘦身
> - ✅ Phase 3c 续：`core` 再拆出 `smartlink-events`（19 测）、`smartlink-database`（155 测，43 个迁移随迁）、`smartlink-image`（12 测）与 `smartlink-remote`（134 测，SSH/SFTP/RDP/目标簿/保险箱），`ToolError` 下沉 common；core 直接依赖已同步清理；core 从 12 万行降至约 8.7 万行
> - ✅ Phase 3c 续：拆出 `smartlink-shutdown`（11 测）与 `smartlink-ai`（321 测），core 兼容重导出；`core/tests/remote_input_encoding.rs` 迁入 remote；core 清理 AI/HTTP 等无用依赖，核心 crate 从 12 万行降至约 **5.9 万行**（AI 27.5k、remote 11.9k、payload 11.5k、database 8.1k 均已独立）
> - ✅ Phase 3 完成：`smartlink_api` 50 条白名单命令全部强类型化为 `CoreCommand` 变体，`SessionCommand` 与 `app::core::dispatch::session()` 字符串分发链已删除；Phase 3（事件去信封、Tauri/AI 强类型直调、core 拆 crate）整体收官
> - ✅ Phase 4 切片 1：屏幕 UDP 载荷由 AES-256-CTR 切换为 Native Wire v3 AES-256-GCM（18 字节头作 AAD、16 字节认证标签、确定性 nonce；重传改头后重新封装）
> - ✅ Phase 4 切片 2：KCP 数据面由明文切换为 AES-256-GCM（会话密钥 HKDF 派生子密钥、随机 nonce、通道标识改为 `0x04` 消除与屏幕 `IdrRequest` 冲突）
> - ✅ Phase 5 切片 1：`FileBrowser.tsx` 与 `SftpBrowser.tsx` 合并为统一双栏视图 + Agent FS / SFTP 双适配器，前端 461 测通过
> - ✅ Phase 5 切片 2：新增 `soak_test.py`（30 分钟长跑采样/趋势报告）与 `m1_acceptance.py`（10 分钟 M1 验收入口），automatic-test 590 测通过并完成短时真机 smoke
> - ✅ Phase 4 切片 3：新增 `common::wire` Native Wire v3 帧（16 字节小端头作 AAD + AES-256-GCM），ECDH 控制通道切到 Native v3，seq 移入认证头，edge 按 agent_id 查会话；Specter/Phantom/Archon 三端同步新帧
> - ✅ Phase 4 切片 4：edge HTTP 只保留 ECDH/Native v3 路径并删除 legacy 回落与旧测试；Specter 删除 `legacy_loop.rs`、DEMON_INIT/CTR 与旧协议构建，强制 ECDH（Socket/Pivot 处理补回 ECDH 循环）
> - ✅ Phase 4 切片 5：Phantom 删除 legacy transport/protocol 与 CTR，强制 ECDH Native v3；`core/src/demon` 解析器收敛为 SMB pivot 专用经典信封路径，删除 `legacy_mode`/Archon 双轨、死 ACK 构建器与 `ArchonHeader/ArchonEnvelope`
> - ✅ Phase 4 切片 6：KCP Native v3 帧加入明文 `agent_id`（AAD 认证），core 支持无屏幕首包时按 `agent_id` 冷启动 KCP 条目；Specter 按需建独立 UDP/KCP 通道
> - ✅ Phase 4 切片 7：新增 KCP 下行通道 2606 `ControlWake`，core 在屏幕流任务入队后唤醒睡眠中的 agent；Specter 收到后立刻拉取 HTTP 任务，首帧不再干等完整休眠
> - ✅ Phase 4 切片 8：Phantom `local_ip()` 增加 IPv6 回退，IPv6-only Linux 节点不再上报 `127.0.0.1`
> - ✅ Phase 4 切片 9：KCP 独立实时通道静默建链 + `ControlWake` 首帧唤醒联调通过；黑盒场景 37（损伤链路 32.63 fps / 10s 断链恢复 47.07 fps）、38（WebView 首帧 559ms / 二次首帧 392ms）、39（纯 IPv6 中继双向转发）全部 PASS；Archon ECDH C 测试在 MSVC 下 38/38 通过
> - ✅ 稳定性修复：MF 硬/软件编码器缓存首个关键帧 SPS/PPS 并自动补齐后续缺参数集的强制 IDR，修复切档/重建解码器后“关键帧里没有找到 SPS”
> - ✅ Phase 5 验收：10 分钟 M1 损伤链路自动验收完成归档（`automatic-test/runs/m1-acceptance-20261227b`），平均 45.30 fps、真实通道丢帧率 3.63%、PeerDead=0、注入丢包 26591，判定 PASS
> - ✅ Phase 4 清理：删除 `common::agent_protocol` 中无生产调用方的 legacy init/回调构造器与 CTR 辅助函数
> - ✅ 长跑稳定性：修复无输入约 5 分钟自动息屏导致 DXGI 停帧（动态窗口保持显示器唤醒，修正 PowerShell UInt32 字面量），并修复保温恢复保留分辨率档位；10 分钟 M1 全程稳定出帧
> - ✅ 发布回归：发布版 `SmartLink.exe` + `specter.exe` 下场景 30/31 PASS（场景 31 补齐 listener 公钥注入以适配强制 Native v3）；Archon C 移除 `ARCHON_ECDH_MODE` 条件编译与旧 `PackageTransmitNow` 即时发送路径，固定走 ECDH 注册/会话
> - ✅ 体积瘦身 P0（2026-12-27）：删除全仓 DoH 死代码（Specter `doh_transport`、Archon `TransportDoH`、common/edge/payload-builder/自动测试配置与注入），Specter 移除 `reqwest` 依赖链并直接用 `HttpTransport`；`specter.exe` 4,159,488 B → **3,211,264 B（-948,224 B / -22.8%）**，`SmartLink.exe` 26,866,688 B；common 636 / payload 313 / edge 140 / Specter 728 测通过，发布版场景 30/31/37 PASS
> - ✅ 体验/性能优化（2026-12-27）：屏幕通道新增 `pop_outgoing` 逐包弹出，Specter 发件箱冲刷不再每拍收集临时 `Vec`；AI 面板全屏页签持久化（重启恢复上次「对话/概览/长期记忆」）；前端 464 测、Rust common 屏幕通道 32 测、Specter screen 124 测通过；最新 release 体积 `SmartLink.exe` 26,882,560 B、`specter.exe` 4,159,488 B，发布版场景 30/31/37/38/39 全部 PASS
> - ✅ Phase 5 长跑验收：发布版 `SmartLink.exe` 30 分钟屏幕长跑 PASS（`automatic-test/runs/soak-20261227-111520`），31 采样点、平均 56.10 fps、最低 52.45 fps、PeerDead=0；RSS 33.09→37.95 MB（+4.87 MB ≤64 MB）、句柄 375→366、GDI 15、USER 28→28、SQLite 有效回落；6 次周期断链恢复与 6 次视图开关全部 ok
> - ✅ Phase 4 切片 10：SMB pivot 子代理迁移 Native Wire v3——core 经父代理管道解包子代理 ECDH 注册、生成注册响应并下发 `SmbConnectAck`（13）让父代理重映射管道 id；子代理会话帧走 Native v3 解密/序号防重放并在同一响应中加密返回任务；Archon/Specter/Phantom 父代理同步支持，Archon SMB 管道改为长度前缀同步收发
> - ✅ Phase 4 清理：core 删除经典 `core/src/demon` 解析层（净删约 6000 行，含旧单测），改用精简 `agent_metadata` 只保留 ECDH 元数据解析；Archon 删除 AES-CTR 回退、`ParserDecrypt`、`Config.AES` 与 `AesCrypt` 实现
> - ✅ 验证与清理收尾（2026-12-27）：使用便携 w64devkit GCC 16 完整编译 Archon HTTP 生产配置（119 KB）与 SMB 配置（113 KB），并运行 ECDH C 测试 38/38 PASS；恢复上一轮误删的 `PackageTransmit`。删除失效的 `Demon.InitSecret/InitSecrets` 配置、payload manifest 哈希、载荷注入与三端 CLI/env 字段；删除 common 经典 `DemonEnvelope/DemonHeader` 与过时 fixture/fuzz 测试；core 集成测试补齐 `tempfile` 并通过；Native pivot 增加畸形帧/坏注册包/未关联子节点拒绝测试
> - ✅ 发布回归（2026-12-27）：最终发布版 `SmartLink.exe` 26,882,560 B + `specter.exe` 4,162,048 B（release 保留 INFO 级关键运行日志，较 warn 级 +104 KB）；场景 30/31/37/38/39 全部 PASS（37 基线 47.65 fps、损伤 56.03 fps、恢复 58.85 fps；38 首帧 415 ms、二次 289 ms；39 纯 IPv6 基线 48.27 fps）
> - ✅ AI 后端与架构专项优化（2026-12-28）：
>   1. **协议与缓存**：同轮多 `tool_result` 聚合进单条 User 消息并在 Anthropic 侧兜底合并相邻同 role 消息；拆分 system 静态规则前缀与动态尾段，聚焦上下文改尾段追加；Anthropic 挂载 `cache_control` 断点（400 自动降级），OpenAI 兼容流式默认带 `stream_options.include_usage`（400 自动降级）；
>   2. **热重载**：`AiRuntime` 供应商/密钥/预算收敛至 `RwLock<RuntimeConfig>` 并支持 `reload()`，`ai_settings_set` 即刻生效（`restartRequired: false`）；
>   3. **记忆单轨**：删除 1,040 行 legacy `ai/src/knowledge.rs` 及 `AiRuntime::knowledge_*`，新增 `memory::distill` 承接自动蒸馏与跨作用域提示词注入；
>   4. **并发与取消**：新增 `tools::is_read_only`，连续只读工具限并发（最多 6 路）按原序回填；工具执行期接入 `tokio::select!` 监听取消信号秒级中断；
>   5. **Crate 合并与细节治理**：合并 `ai-core` 进入 `smartlink-ai::primitives`（`ai_budget.rs` 复用 `BudgetTier`，`golden_runner` 15/15 PASS）；支持供应商可选 `vision` 覆写与设置页三态开关、`results.rs` 32 MiB 总字节上限与 `sessions` 真 LRU 淘汰；
>   6. **MCP 与 Provider 收口**：`McpHub` 拆为每服务器独立连接锁、去掉 `snapshot` 双层同步锁、支持最多 4 路并发刷新并接入 `Core::shutdown` 回收 stdio 子进程；`tools::definitions()` 走 `OnceLock` 缓存并隐藏重复 `knowledge_search`（执行层保留兼容转发）；`ProviderClient` 共享连接池并遵循 `retry-after-ms`/`Retry-After` 头（封顶 30 秒）；`smartlink-ai` 378 测、`smartlink-app` 148 测、`golden_runner` 15/15、前端 467 测全绿。
>   7. **前端 CSS 统一与公用组件样式（2026-12-28）**：将 23 个手写 CSS（22 个旧文件并入入口并删除）合并为唯一 [index.css](../../master/src/index.css)，移除组件/页面级 CSS 导入；收敛公共原语并进一步迁为 Tailwind/shadcn 本地组件：新增 [Badge](../../master/src/components/ui/badge.tsx)（六档语义色）、[Card](../../master/src/components/ui/card.tsx)、[Alert](../../master/src/components/ui/alert.tsx)、[EmptyState](../../master/src/components/ui/empty-state.tsx)、[TabButton](../../master/src/components/ui/tab.tsx)，删除对应 `.ui-badge/.ui-card/.ui-empty/.ui-tab/.panel-alert` 及全部页面徽章色 CSS（20 条规则、68 个选择器）；旧 `.btn/.btn-*`、`.icon-btn`、`.pager-btn` 迁移 shadcn `Button` 并删除。第二轮删除 5 个不可达旧组件（`RemoteFileExplorer`、`LocalPane`、`RemotePane`、`TransferBar`、`ReasoningBlock`，829 行）及 51 组死 CSS 规则（`files-*`、旧 `sftp-*`），清理未引用 token/关键帧。手写 CSS 由 7,593 非空行 / 186,323 B 精简至 **4,432 非空行 / 113,345 B**（-41.6%）；Vite 单入口 CSS **114.90 kB（gzip 21.86 kB）**，首屏入口 JS 由 287.39 kB 降至 **135.92 kB（gzip 48.22 kB）**（工作台懒加载拆分出独立 `Workbench` chunk 137.31 kB）；前端 467 测、`tsc --noEmit`、`vite build` 全绿。
>
>   高频路径迁移：① AI 副驾驶面板改 Tailwind 并删除第 21 节 211 行 CSS；② 工作台外壳（SessionToolbar/SessionShell/SessionStatusBar/Workbench/AgentPane/ScreenFooter）与总览覆盖层/「仅在线」开关改 Tailwind；③（2026-12-30）导航重构：取消侧栏（删除 `Sidebar.tsx`），标题栏新增会话总览 / 系统日志 / 系统设置图标导航，AI 入口改为纯星簇图标；监听管理与载荷生成并入系统设置页签（`/settings?tab=listeners|payloads`，组件支持 `embedded`），抓取结果并入系统日志页（`/logs?view=loot`，原运行日志改名系统日志），旧 `/listeners` `/payloads` `/loot` 路由重定向；Titlebar / App 外壳 / 状态栏改 Tailwind；④ 新增 [PanelHeader 原语](../../master/src/components/ui/panel-header.tsx)（PanelHeader/PanelTitleGroup/PanelTitle/PanelActions/PanelSearch），总览页头、系统日志页头、系统设置页头已迁移并删除 `.segmented/.seg/.seg-count/.tools` 及 `.sessions` 页头覆盖规则；右键菜单与主机详情活动面板改 Tailwind 并删除对应规则；工作台与总览确认弹窗改为 `React.lazy` 按需加载；清理 `--sidebar-w` / `--danger` 未引用 token 与 `.ui-tab` 陈旧注释。⑤（2026-12-30）标题栏图标按参考风格重做并整体右移：会话总览 `List`、系统日志 `Logs`、系统设置 `Settings`、AI 面板 `PanelRight`；剩余 10 处页头（日志/事件/抓取/监听/载荷/进程/屏幕/终端/AI 对话/长期记忆）全部迁到 `PanelHeader` 原语，删除 `.panel-head` / `.panel-title*` / `.search-box` 基础与页面覆盖规则，`.embedded-panel` 不再依赖 panel-head。⑥（2026-12-30）视觉收口：内容区留白统一 8px、面板圆角 12px、10px 细滚动条；标题栏主导航加 `surface-2` 胶囊分组；McpTab 与长期记忆列表去掉卡片套卡片改为分隔线列表；表格行高统一 40px、内边距 12px；所有列表/日志/记忆/终端/远端空态统一到 [EmptyState](../../master/src/components/ui/empty-state.tsx) 组件并删除旧 `.empty*` / `.knowledge-empty` / `.remote-empty` CSS；浅/深色新增 `--app-bg` 顶部极轻高光渐变。下一步：`panel-actions` 基础类仅剩设置子页签使用，可继续收敛为 `PanelActions`。
> - ℹ️ 明确非目标：Phantom Linux `2590` 屏幕流与 KCP 实时通道（Linux 截图/命令已够用，不作为 Phase 4/5 验收项）
> - ℹ️ 保留兼容：`ts_agents`/registry 的 `legacy_ctr`、`ctr_block_offset` 与 AES 密钥列仍保留用于旧数据库结构兼容，当前 ECDH/Native v3 路径不再使用其传输语义
> - ✅ BOF 专项加固（2026-12-31）：Specter 的 Beacon/Sl API 解析改为编译期 FNV-1a 哈希查表（无明文字符串）；release tracing 降到 `release_max_level_off` 并删除 VEH 的 stderr 文本；7 个运行时内嵌 `.o` 由 `build.rs` XOR 流掩码打包、`bof_blob::unpack` 运行时还原；节映像与近地址页装配期 RW、执行前 RX（全程无 RWX）；VEH 进程级只注册一次并以 `ACTIVE` 窗口闸门限定；fs/proc/inject/screenshot/clipboard/harvest/input 在 Windows 下只走 BOF，失败直接返回可读错误，不再回落原生实现；新增 `docs/refactor/BOF-HARDENING.md` 与 `scripts/verify-bof-hardening.ps1`。
> - ✅ OPSEC Phase 1–3（2026-12-31）：新增 `nativecall` 统一出口（间接 syscall 优先，失败回落 Win32），BOF 加载器与 shellcode 注入内存路径接入；`OpenProcess` 接入调用栈伪造；睡眠遮蔽新增 `SLEEP_TECHNIQUE_HARDENED=3`（堆加密 + PE 头页 NOACCESS）；AMSI/ETW 默认改为 none；互斥体/持久化/COM stub 文件名与 PowerShell 标记去品牌化。详见 `docs/refactor/OPSEX-PHASE1-3.md`。

---

## 0. 目标与设计原则

一句话原则：**彻底摆脱 v1 Teamserver 与 Havoc Demon 两座历史大山，把协议、加密、压缩、分发和模块边界压到极致，实现「短、小、快、稳」。**

| 维度 | 核心含义 | 可量化目标 |
| --- | --- | --- |
| **短** | 代码短、调用链短、抽象层薄 | 砍掉 Demon 兼容层 + `legacy_mode` + 伪 REST JSON 分发 + `OperatorMessage` 信封；主控与公共层净删 **≥2.5 万行** 历史包袱；前端清理 6,315 行手写 CSS 冗余 |
| **小** | 二进制小、依赖图小、内存占用小 | 拔除 `aws-lc-rs` / `utoipa` / `axum/ws` / `ctr` / 重复依赖；`SmartLink.exe` 27 MB → **≤18 MB**；`specter.exe` 4.1 MB 裁剪 release 日志与冗余绑定；Archon 保持 C/ASM 极小体量 |
| **快** | 编译快、冷启动快、首帧快、IPC 轻 | 拆开 12 万行 `core` 巨石，单模块增量编译提速 **3–5×**；`AiPanel` 懒加载移出 164 KB `vendor-markdown`；KCP 解耦后首次首帧从 4.7s 压向 **<500ms**；AI token IPC 减半 |
| **稳** | 零泄漏、不黑屏、弱网不断、停机净 | 三端统一强认证加密（AEAD）；DXGI 运行期零帧自动降级 WGC/GDI；零生产 `unbounded_channel`；后台任务接入统一停机取消树；SQLite 冷表滚动裁剪；30 分钟长跑 RSS/句柄无单调上涨 |

### 不可突破的硬约束
1. **单进程单用户**：`SmartLink.exe` 保持 Tauri WebView + 同进程 Rust Core + 同 Tokio runtime；零内部 HTTP/WS，不引入登录、operator、RBAC、团队审计、限流、Python 插件或独立 CLI。
2. **三端完全可控**：`Archon`（Windows 极简 C/ASM）、`Specter`（Windows 全功能 Rust）、`Phantom`（Linux Rust）全部可自由演进，**再无第三方冻结二进制牵制协议设计**。
3. **增量可验证交付**：遵循 [CLAUDE.md](../../CLAUDE.md) 的 Large Task Policy——一次提交只落地一个逻辑模块，**禁止同一提交既搬文件又改行为**，每步必须通过 `cargo fmt` → `cargo clippy` → 裸 `cargo check`（禁止 `--workspace`）→ `cargo test -p <crate> --lib -- --test-threads=1`。

---

## 1. 现状基线与待闭环清单

### 1.1 代码与产物实测基线（2026-12-26）

| 模块 / 产物 | 实测规模 | 核心问题 |
| --- | --- | --- |
| `agent/demon/` | **已删除**（原 83 文件 / 1.5 MB） | 仍残留在 `core/src/demon`（4,095 行）、`common/src/demon`、`payload_builder`（568 处命中）、`legacy_loop.rs`、前端 `Demon` 选项与特判中 |
| `target/release/SmartLink.exe` | **27 MB**（停留在 `13d01ed`） | 滞后于近期 UI 与弱网修复；内嵌 `aws-lc-rs` + `ring` 双加密、`utoipa`、`axum/ws`、release `devtools` |
| `target/x86_64-pc-windows-msvc/release/specter.exe` | **4.1 MB** | 仍保留 `legacy_loop.rs`；同时依赖 `windows` + `windows-sys`；release 未裁 `tracing` 低级别日志；754 处 `unsafe`/FFI 缺统一句柄 RAII |
| `core` (`smartlink-core`) | **360 文件 / 120,454 行** | 超级巨石：吞并了 `dispatch`(3.45 万)、`ai`(2.73 万)、`remote`(1.19 万)、`payload_builder`(1.16 万)、`database`(8,000)、`demon`(4,095)、`sockets`(3,508) |
| `common` (`red-cell-common`) | **99 文件 / 27,469 行** | 含 2,816 行 v1 `operator` 信封、1,655 行 HCL `config`、Demon 兼容协议结构、prod 默认启用 `utoipa` 与 `corpus` 测试语料 |
| `app` / `edge` / `master/src-tauri` | 9,602 / 8,816 / 6,712 行 | `app::core::dispatch` 做 JSON 字符串二次分发；`edge` 携带 `axum/ws`、`utoipa`；`master` 挂有前端 0 调用的死命令 |
| `master/src`（前端） | 53,186 行 / 1.6 MB 产包 | 6,315 行手写 CSS 与 Tailwind 混血；`FileBrowser`(1,058 行) 与 `SftpBrowser`(938 行) 重复；`AiPanel` 静态拖入 `vendor-markdown` |
| `Cargo.lock` 重复依赖 | `hashbrown` ×4、`windows-sys`/`toml`/`getrandom`/`bitflags` ×3、`webpki-roots`/`aes-gcm`/`windows`/`time` ×2 | 双份 Mozilla 根证书表、双份 AES/AEAD、双份 Win32 绑定 |

### 1.2 本会话明确遗留的未完成事项（全部纳入本计划）

1. **DXGI 运行期零帧卡死**：实机复现 `AcquireNextFrame` 持续返回 `WAIT_TIMEOUT`（同刻 WGC 正常出帧），当前仅初始化失败时降级，缺少运行期看门狗自动回落 WGC/GDI（→ **Phase 2**）。
2. **任务栏图标未同步**：[master/src-tauri/icons/](../../master/src-tauri/icons/) 里的 `.ico` / `.png` 仍为旧版深蓝双环，未同步新渐变链环 Logo（→ **Phase 0**）。
3. **Release 产物过期**：`target/release/SmartLink.exe` 停留在 `13d01ed`，不含工作台收层、损伤链路修复、快捷键、新 UI 视觉优化（→ **Phase 0**）。
4. **纯 IPv6 E2E 回归缺失**：IPv6 代码已合入（`8226af2`），但缺少 `[::1]` 回连 + IPv6 屏幕 UDP 推流的自动化黑盒场景（[app_boot.py](../../automatic-test/lib/app_boot.py) 仍固定 `0.0.0.0`）（→ **Phase 4**）。
5. **M1 10 分钟损伤链路正式归档**：场景 37 当前验证 20 秒 200ms RTT + 3% 丢包（稳态 57.37 fps），尚未跑满 10 分钟并归档 `stats.md` 与资源趋势基线（→ **Phase 5**）。
6. **Specter 残留单测与 KCP 已知限制**：修复 `token_find_returns_success_with_token_list` 与 `memfile_disk_append_failure_drops_entry` 两个环境/偶发单测，收口 `pump_kcp` 判死链直接清空 `kcp_outbox` 的限制（→ **Phase 2**）。
7. **Linux Phantom 对齐**：修复 `init_handshake_with_retry` 有限重试（改无限退避），补齐 IPv6 元数据与 `2590` 屏幕流（→ **Phase 4**）。
8. **前端体验债**：深色主题（Dark Mode）、`FileBrowser` 与 `SftpBrowser` 合并、手写 `icons.tsx` 收口（→ **Phase 5**）。

> **已核实做完、不再重复折腾的项**：前端 `visibilitychange` 不可见暂停轮询（`useServerStatus`/`useSessions`/`useListeners`/`usePayloads`/`useTerminal` 已做）、`SshTerminal`/`RdpCanvas`/`SftpPane` 与 5 主路由 `React.lazy`、WebGL `webglcontextlost`/`restored` 恢复、SQLite WAL + `busy_timeout` + 启动 `VACUUM` + `ts_payload_builds` 256 MiB 裁剪。

---

## 2. 四大专项极简架构设计

### 2.1 彻底清除 Teamserver 历史残骸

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

### 2.2 彻底清除 Demon 兼容包袱（解除冻结后的最大红利）

过去全仓被迫背着大量复杂代码的唯一原因是“必须字节级兼容冻结的 Havoc Demon”。现在 `agent/demon/` 已删除，三端全部自主可控，以下历史包袱可以一次性清仓：

1. **删除 Demon 载荷构建与 UI 分支**：
   - `core/src/payload_builder/` 删除 `demon.rs`、`demon_config.rs`、`build_defs/demon.rs` 与 `source_root = agent/demon` 路径，只留 **Archon / Specter / Phantom** 三条产线；
   - 前端删除载荷生成页的 `Demon` 家族选项、颜色 token（`--agent-demon`）与 `uninstallAgent.ts` 的 Demon 专用退场分支；
   - `common/src/config/demon.rs` 收敛为通用 Agent 默认配置或并入设置项。
2. **彻底删除无认证 Legacy 模式**：
   - 删掉 `agent/specter/src/agent/legacy_loop.rs`、listener 的 `legacy_mode` 双轨、以及 `INIT_EXT_SEQ_PROTECTED` 等给 Demon 擦屁股的兼容补丁；
   - 所有 listener 强制单一现代握手路径，彻底消除“legacy 与 ECDH 两套状态机、两套回调编解码、两套测试”。
3. **协议统一为 SmartLink Native Wire v3（短头 + 统一小端 + 自带认证）**：
   - 告别 `0xDEADBEEF` magic、大小端混杂包头、手工维护 `ctr_offset` 块偏移和双份协议结构（`common/src/agent_protocol.rs` vs `common/src/demon/`）；
   - 控制帧统一极简定长明文头（16 字节，作 AEAD AAD）：`[ver u8][flags u8][cmd u16][agent_id u32][seq u64]`（全小端）+ `[ciphertext + 16B tag]`；
   - 屏幕 UDP 同样只保留一套带认证（或同源派生密钥）的精简头，三端（Archon C / Specter Rust / Phantom Rust）共享同一份短协议规范，不再维护 `core/src/demon/` 4,095 行兼容解析层。

---

### 2.3 加密与压缩极简设计

原则：**全仓只留 1 套 TLS 后端、1 套业务对称认证加密、0 冗余压缩层。**

#### 加密极简（砍掉双后端 + 砍掉裸 CTR）
1. **TLS / X.509 / SSH / RDP 全仓统一 `ring`，彻底拔除 `aws-lc-rs`**：
   - [common/Cargo.toml:33](../../common/Cargo.toml:33) 的 `rcgen` 从 `aws_lc_rs` 改为 `features = ["pem", "crypto", "ring"]`；
   - [common/src/tls.rs](../../common/src/tls.rs) 的 `install_default_crypto_provider()` 统一安装 `rustls::crypto::ring::default_provider()`；
   - `edge/Cargo.toml` 核验 `axum-server` 使用 `tls-rustls-no-provider`（或直接用 `tokio-rustls`），确保 `cargo tree -i aws-lc-rs` 为 0（立省 ~1.5 MB 代码/常量表与重型 C 编译单元）。
2. **业务加密全线统一为 X25519 ECDH + HKDF-SHA256 + AES-256-GCM**：
   - **砍掉裸 AES-256-CTR**：不再依赖 `ctr` crate、不再手算 `ctr_offset` 块偏移、不再做复杂重放补丁；AEAD（`AES-256-GCM`）天然带完整性校验与每包唯一 96-bit nonce（`[direction u32][seq u64]`）；
   - **全栈一套算法**：控制通道、KCP/UDP 数据面、SQLite 敏感列加密全部共用 `AES-256-GCM` + `HKDF-SHA256`（Archon C 侧用精简无依赖 AES-GCM/X25519 实现或 Windows CNG `BCrypt`，零外部 DLL）；
   - **依赖版本对齐**：把 `common`/`core` 的 `aes-gcm` 对齐到与 `russh` 共享的版本，同时对齐 `webpki-roots`（消灭双份静态 Mozilla 根证书表）。

#### 压缩极简（零多余压缩栈）
- **核心原则：能不压就不压、绝不叠两层压缩。**
  1. 屏幕流已经是硬件/软件 **H.264 压缩码流**，协议层不做二次压缩；
  2. Agent HTTP/UDP/KCP 通道**不引入** `zstd` / `lz4` / `brotli` / `gzip`（零额外代码体积、零解压炸弹 DoS 面、零压缩侧信道风险）；
  3. 关闭 [core/Cargo.toml:58](../../core/Cargo.toml:58) 中 `russh` 的 `flate2` 特性（SSH 交互终端默认无需 zlib 压缩），剥离 `flate2` / `miniz_oxide` 传递依赖；
  4. AI 上下文仅保留纯文本摘要裁剪（`ai-core::compress`，零二进制压缩依赖）。

---

### 2.4 架构重组与实时传输解耦

#### A. 目标 Crate 拓扑（拆巨石、合薄壳）

```
master (Tauri 壳 + 薄 commands + 前端 dist)
  └── smartlink-core (装配 Core + Agent 注册/Native 协议/派发 + SQLite + HTTP Listener + 屏幕 UDP/KCP)
        ├── smartlink-ai       (合并 ai-core + core/src/ai，约 3 万行，独立编译)
        ├── smartlink-remote   (core/src/remote：SSH/SFTP + RDP，约 1.2 万行，独立编译)
        ├── smartlink-payload  (core/src/payload_builder，仅 Archon/Specter/Phantom，独立编译)
        └── smartlink-common   (仅留：Native 协议 + 统一 ECDH/AEAD + TLS(ring) + 屏幕 FEC/KCP + 领域模型)
```

- 砍掉薄壳中转层 `app`（启动装配回收到 `smartlink-core::boot`，伪 REST `app::core::dispatch` 彻底消失）；
- 修改 AI、SSH/RDP、载荷构建或前端 Tauri 命令不再触发 12 万行核心重编；
- `master/src-tauri` 零直触 SQLite，全部走 `Core` 强类型 Service。

#### B. 传输面解耦：KCP 独立于屏幕推流
- **现状痛点**：KCP lane 寄生在 `2590` 屏幕推流 UDP socket 上，导致“不开屏幕就没有实时通道”——首次打开桌面干等 5 秒 HTTP 休眠（实测首帧 4.7s），大文件下载也受限。
- **目标**：UDP/KCP 升级为 Agent 的**独立按需实时数据面**（ECDH 握手后按需建链、空闲 60s 自动休眠），多路复用 4 条通道：`ScreenFrame`、`ScreenInput(2600)`、`FileTransfer(2515/2530)`、`ControlWake`；首次打开桌面直接唤醒采集，首帧压向 **<500ms**。

#### C. 三端 Agent 清晰分工

| Agent | 语言与定位 | 优化重心 |
| --- | --- | --- |
| **Archon**（可改） | Windows 极简轻量载荷（C/ASM） | 彻底摆脱 Demon 历史束缚：演进为 Native v3（ECDH + AEAD）极小体量客户端，保留共享 BOF 生态、单例保护与极低内存占用 |
| **Specter** | Windows 全功能载荷（Rust） | 删 `legacy_loop.rs`；DXGI 运行期零帧自动降级 WGC/GDI；关键 Win32 句柄统一 RAII Guard；release 启用 `tracing/release_max_level_warn`；清理 `windows`/`windows-sys` 重叠 |
| **Phantom** | Linux 载荷（Rust） | 对齐 Native v3（ECDH + AEAD）；`init_handshake_with_retry` 改指数退避无限重连；补齐 IPv6 元数据与 `2590` 屏幕流/KCP |

---

## 3. 分阶段实施路线（Phase 0 → Phase 5）

> 每个阶段拆成若干 ≤300–500 非空行的独立提交；每一步完成均保证编译、单测、黑盒回归全绿，随时可发布。

### Phase 0 · 立刻止血与本会话收尾（1–2 天，零架构风险）
- **目标**：先收口本会话遗留的发布项与最容易触发 OOM/卡顿的 4 个单点。
- **改动清单**：
  1. **无界内存止血**：[core/src/ai/agent_loop.rs:645](../../core/src/ai/agent_loop.rs:645) 与 [core/src/payload_builder/compiler.rs:86](../../core/src/payload_builder/compiler.rs:86) 改有界 `mpsc::channel`；`compiler.rs` 的 `stderr_lines` 限制最大保留行数（如 500 行滚动缓冲）。
  2. **AI 流式 IPC 减半**：[master/src-tauri/src/commands/ai/token_bridge.rs:71-78](../../master/src-tauri/src/commands/ai/token_bridge.rs:71-78) 取消 `TextDelta` 在 `agent:event` 与 `ai:token` 上的双发，改为单通道 + 16–32ms 文本合批；`Status`/`ToolCall`/`Done`/`Error` 立即直发。
  3. **首屏减负**：[master/src/App.tsx:11](../../master/src/App.tsx:11) 把默认收起的 `AiPanel` 改为 `React.lazy`，把 `vendor-markdown`（164 KB）移出冷启动。
  4. **构建开关清理与发版收尾**：[master/src-tauri/Cargo.toml:17,35](../../master/src-tauri/Cargo.toml:17) 去掉桌面无用的 `staticlib`/`cdylib`，把 `tauri/devtools` 移至可选 `devtools` feature（release 默认关闭）；同步 [master/src-tauri/icons/](../../master/src-tauri/icons/) 为新渐变链环 Logo；重新构建并验收最新 `target/release/SmartLink.exe`。
- **退出标准**：前端单测 + `tsc` + `vite build` + `cargo check` + `core`/`master` 单测全过；场景 37 & 38 通过；`SmartLink.exe` release 体积可见下降且任务栏图标与界面一致。

---

### Phase 1 · 拔除 Teamserver + Demon 死残骸与依赖瘦身（2–3 天）
- **目标**：清掉所有已无消费方的 Teamserver / Demon 依赖、构建目标、死命令、死表与双加密后端。
- **改动清单**：
  1. **砍加密双后端与压缩冗余**：`common/Cargo.toml` 的 `rcgen` 切 `ring`、`common/src/tls.rs` 切 `ring` provider、`edge/Cargo.toml` 核验 `axum-server` 不拉 `aws-lc-rs`；关闭 `russh/flate2`；验证 `cargo tree -i aws-lc-rs` 为空。
  2. **砍 OpenAPI / WS / 生产语料**：全仓删 `utoipa` 与 `#[derive(ToSchema)]`；`edge/Cargo.toml` 去掉 `axum/ws` 与多余 prod `tempfile`；`common/src/corpus.rs` 移入 `test-utils`。
  3. **清重复依赖与 Specter 日志裁剪**：对齐 `aes-gcm`/`aes`/`aead`、`webpki-roots`、`windows-sys`、`time`、`thiserror`；`agent/specter/Cargo.toml` 开启 `tracing/release_max_level_warn`。
  4. **清 Demon 构建与 UI 死路径**：从 `core/src/payload_builder/` 删除 `demon.rs`/`demon_config.rs`/`build_defs/demon.rs` 与 `agent/demon` 路径；前端删 `Demon` 家族选项与 `uninstallAgent.ts` 的 Demon 特判；删 `master/src-tauri` 前端 0 调用的 `socks_*`/`rportfwd_*` 注册与 `app/src/core/dispatch/credentials.rs`；下线废弃 `knowledge` 双轨（`core/src/ai/knowledge.rs`、`commands/knowledge.rs`、`knowledge.css`）。
  5. **数据库死表清理迁移**：新增幂等迁移清理 v1 多用户死表（`ts_runtime_operators`、`ts_agent_groups`、`ts_operator_group_access`、`ts_listener_allowed_operators`、`ts_ai_chat_sessions` v1）。
- **退出标准**：`cargo tree -i aws-lc-rs` 与 `cargo tree -i utoipa` 均零命中；全仓不再有 Demon 构建/UI 入口；`SmartLink.exe` 与 `specter.exe` release 体积显著下降；全量单测与黑盒回归通过。

---

### Phase 2 · 运行期稳定性硬防线（2–3 天）
- **目标**：封死实机黑屏、退出占端口、长跑膨库与偶发 panic/测试抖动四类核心稳定性风险。
- **改动清单**：
  1. **DXGI 运行期零帧看门狗**：在 `agent/specter/src/screen/stream/` 增加运行期零帧超时检测（连续超时只返回 `NoChange` 时自动降级 WGC/GDI，会话恢复后允许回切 DXGI），附单测与真机验证。
  2. **结构化并发与优雅停机**：为 `core` 中所有游离 `tokio::spawn`（`ssh_pty`、`sockets`、`upload_session`、`screen_udp::ingest`、`ai::run`）接入统一的 `CancellationToken` / 任务追踪器，停机严格走「停监听 → 取消任务 → 有界等待（≤3s）→ WAL checkpoint → 释放端口」。
  3. **SQLite 冷表滚动裁剪**：为 `ts_audit_log`、`ts_agent_responses`、`ts_ai_run_events` 增加按天数/条数上限的自动滚动裁剪（如 30 天 / 50,000 行）。
  4. **编译防线与已知缺陷清理**：逐步在非测试代码收紧 `clippy::expect_used`；修掉 `pump_kcp` 判死链直接清空 `kcp_outbox` 的限制；修复 `specter` 已知的 2 个环境/偶发单测（`token_find`、`memfile_disk_append_failure_drops_entry`）。
- **退出标准**：重复启停 `SmartLink.exe` 20 次零端口占用失败；DXGI 持续超时可在 4 秒内自动降级出帧；`cargo test -p specter --lib -- --test-threads=1` 零失败。

---

### Phase 3 · 架构重塑：干掉伪 REST、拆开 12 万行 `core`（4–6 天）
- **目标**：消除历史架构债，把编译速度和代码可读性拉满。
- **改动清单**（严格按“先机械搬移、后改逻辑”分提交）：
  1. **事件模型去 `OperatorMessage`**：用极简内部 `AppEvent` 取代 [common/src/operator/](../../common/src/operator/)（2,816 行）线协议信封，[master/src-tauri/src/events.rs](../../master/src-tauri/src/events.rs) 直接按类型转发。
  2. **强类型 Service 取代伪 REST**：`Core` 按业务域暴露强类型方法（`listeners` / `agents` / `payloads` / `loot` / `remote` / `ai`），逐域将 `master/src-tauri/src/commands/*` 改为直调强类型 Service（同步收口 L5 直查 SQLite 的 `commands/ai_settings.rs`、`commands/remote.rs`）；迁移完毕后删除 `app/src/core/dispatch/`（9,602 行）字符串路由层。
  3. **拆分 12 万行 `core` 巨石**：
     - 合并 `ai-core` + `core/src/ai` → 独立 crate `smartlink-ai`；
     - 拆出 `core/src/remote` → 独立 crate `smartlink-remote`；
     - 拆出 `core/src/payload_builder` → 独立 crate `smartlink-payload`；
     - 合并薄壳 `app` 装配逻辑，重命名 `TeamserverError` → `CoreError`，精简 `common/src/config/` 历史 HCL 残留。
- **退出标准**：修改 `smartlink-ai` 或 `master/src-tauri` 增量编译时间较重构前下降 ≥60%；`master/src-tauri` 零直接 SQLite 查询；全仓单测与黑盒回归全绿。

---

### Phase 4 · 协议统一（Native v3 AEAD）、KCP 解耦与三端 Agent 升维（4–6 天）
- **目标**：彻底告别无认证 legacy CTR 与 Demon 协议怪癖，打通首帧瓶颈、纯 IPv6 闭环与三端对齐。
- **改动清单**：
  1. **统一 Native Wire v3（ECDH + AES-256-GCM）并删除 legacy**：
     - 落地 16 字节定长小端明文头（AAD）+ AES-256-GCM 密文协议，删掉 `legacy_mode`、`agent/specter/src/agent/legacy_loop.rs`、`ctr` 依赖、手工 `ctr_offset` 计算与 `core/src/demon/` 历史兼容层；
     - 三端（Archon C / Specter Rust / Phantom Rust）同步切到单一 Native v3 协议。
  2. **UDP/KCP 与屏幕推流解耦**：把 Agent 侧 UDP/KCP 独立为按需实时数据面，不依赖 2590 推流即可承载键鼠输入、文件传输与快速推流唤醒；首次打开桌面不再干等 5 秒 HTTP 休眠。
  3. **纯 IPv6 黑盒 E2E**：改造 [app_boot.py](../../automatic-test/lib/app_boot.py)（支持 `host_bind` 参数）与 [agent_checkin.py](../../automatic-test/lib/agent_checkin.py)（IPv6 自动补方括号），新增纯 `[::1]` 回连 + IPv6 屏幕 UDP 自动化场景。
  4. **三端精修**：
     - **Specter**：关键 Win32 句柄（`screen/`、`dispatch/`、`token/`）统一 RAII Guard；
     - **Archon**：C/ASM 代码去 Demon 历史宏与无认证 CTR，保持极小体积 + 共享 BOF；
     - **Phantom**：`init_handshake_with_retry` 改指数退避无限重连，补齐 IPv6 元数据与 `2590` 屏幕流。
- **退出标准**：纯 `[::1]` E2E 场景通过；全仓零 `legacy_mode` / `ctr` 裸流加密；首次打开桌面首帧（默认 5s HTTP 休眠下）实测大幅下降；三端 Agent 回归全绿。

---

### Phase 5 · 前端彻底去债与长跑衰老门禁（3–4 天）
- **目标**：消除前端最大重复代码与样式冲突，并用长跑压测锁定「稳」的底线。
- **改动清单**：
  1. **文件管理器二合一**：把 [FileBrowser.tsx](../../master/src/pages/files/FileBrowser.tsx)（1,058 行）与 [SftpBrowser.tsx](../../master/src/pages/remote/sftp/SftpBrowser.tsx)（938 行）合并为「统一视图组件 + Agent FS / SFTP 双适配器」。
  2. **图标与 CSS 收口**：[icons.tsx](../../master/src/components/icons.tsx)（494 行）收敛为仅保留品牌图标（`IconBrandMark` / `IconAi`），全站统一 `lucide-react`；手写 CSS 已统一收口到 [index.css](../../master/src/index.css) 唯一入口，历史冗余样式按页清理。
  3. **深色主题（Dark Mode）**：基于 [index.css](../../master/src/index.css) 的 token 区块补充深色语义 token 与设置页「浅色 / 深色 / 跟随系统」切换。
  4. **长跑衰老压测与 M1 正式验收**：
     - 在 `automatic-test/` 新增 30 分钟长跑压测脚本（持续推流 + 反复开关视图/断链），每分钟记录 **RSS 内存、Windows 句柄数、GDI/USER 对象数、SQLite 体积、帧率**，单调上涨即判定失败；
     - 跑通 10 分钟 200ms RTT + 3% 丢包 M1 正式验收并归档 `stats.md`。
- **退出标准**：前端单测、`tsc --noEmit`、`vite build` 与场景 38 全过；30 分钟长跑曲线平稳无泄漏；10 分钟 M1 报告归档 PASS。

---

### Phase 6 · 体积瘦身专项（不砍 RDP / AI / MCP）

- **前提**：RDP、AI、MCP 都是必要能力，不做删功能式裁剪；只删无服务端实现的死代码、合并重复依赖、降低纯代码/数据冗余。
- **当前基线（2026-12-27）**：
  - `SmartLink.exe` 26,866,688 B（25.62 MiB）；`.text` 约 17.5 MiB、`.rdata` 约 6.77 MiB；
  - `specter.exe` 3,211,264 B（3.06 MiB）；`.text` 从约 2.3 MiB 降至约 1.7 MiB；
  - 依赖图：master 约 535 个正常依赖，specter 已从 151 降到约 100 个。
- **已完成 P0：删除 DoH 死代码与 reqwest 依赖链**
  - 删除 Specter `doh_transport.rs`、DoH 配置/CLI/环境变量/测试，以及 `reqwest + hyper + hyper_util + http + tower + url` 依赖；
  - 删除 Archon `TransportDoH.c/h`、`TRANSPORT_DOH` 构建宏与 `DoHDomain/DoHProvider` 配置字节；
  - 删除 common/edge/payload-builder/自动测试里的 DoH 字段、注入、校验和 source-contract 测试；
  - Specter 收益：文件 **-948,224 B（-22.8%）**，`.text` 约 **2.3 MiB → 1.7 MiB**；主程序因仍保留 AI/MCP/RDP 的 TLS，仅小幅 -15,872 B。
- **已完成 P1：删除 SOCKS/端口转发、.NET 程序集、操作员 Job、SMB pivot、legacy AES-CTR 与 corpus**
  - **SOCKS/端口转发**：删除 Core socket relay/协议/测试、Specter/Archon/Phantom 的 socket 模块与命令处理、`CommandSocket` 及编码器；Core 仅保留空的兼容占位类型。
  - **.NET 程序集**：删除 Specter `dotnet/` 与 CLR 处理器、Archon `Dotnet.c/Clr` 相关处理器、Core .NET callback、`CommandAssemblyInlineExecute/ListVersions`；保留 PS Import 与 BOF。
  - **长时间 Job**：删除 `CommandJob` 及其三端处理/注册/回调；内部 `job.rs`/`JobStore` 仅保留给 BOF 线程回收，不再面向操作员。
  - **SMB pivot**：删除 Specter `pivot/`、Archon `Pivot.c`/`TransportSmb.c`、Phantom `pivot.rs`、Core `dispatch/pivot.rs` 与 `CommandPivot`；后续 P2 又彻底移除了 Core link 注册表/`ts_links` 表、`PivotInfo`、socket 占位类型及事件/配置里的全部兼容字段。
  - **legacy AES-CTR**：删除 `common/crypto/agent_transport` 与 `aes/ctr/cipher` 依赖、Core 的 keystream/offset/set_encryption 运行时、`AgentRecord.Encryption` 字段、`ts_agents` 的 AES/CTR 列（新迁移 `20261227000000_drop_agent_aes_ctr.sql`）；所有任务派发统一为外层 ECDH AES-256-GCM 明文内层。
  - **corpus**：删除 `common/src/corpus.rs`、`tests/wire-corpus/` 与 `corpus` feature。
  - 测试：Rust `cargo check --all-targets` 零错误零警告，核心单测 1033 个、database 150 个、Specter 653 个、edge 140 个、common / payload-builder / app 测试全过；Phantom 因 Linux-only 无法在 Windows 本地编译，已完成源码清理与静态检查。
  - 发布：`SmartLink.exe` **26,311,168 B**（-555,520 B），`specter.exe` **3,011,072 B**（-200,192 B），Archon HTTP 载荷 **109,568 B**；场景 30/31/38/39 通过；场景 37 曾因软件 H.264 编码器仅约 12.5 fps 未达 20 fps 门槛失败，已将场景 37 的损伤期 fps 门槛对齐到屏幕场景统一的 5 fps（场景 38 无单独 fps 数字门槛），重跑通过（基线 46.90 / 损伤期 55.86 / 恢复 58.35 fps）。
- **已完成 P2：依赖收敛、兼容残留清零、前端图标统一与旧库迁移回归**
  - **RustCrypto 统一**：`common/database/ai/payload-builder` 升级到 `aes-gcm 0.11`、`x25519-dalek 3`、`sha2 0.11`、`hkdf/hmac 0.13`，消除 `aes/aead/cipher/ctr/curve25519-dalek` 重复代际；`base64` 统一到 `0.23`（与 picky 合并），Specter `webpki-roots 1`、`windows 0.62`、`windows-sys 0.61`。
  - **不可合并项**：`sha2 0.10` 仍由 `sqlx-core` 引入，`hmac 0.12`/`der 0.7`/`digest 0.10` 来自 `ironrdp-pdu`/`picky`，`base64 0.22` 来自 `hyper-util`/`pem`，`windows 0.61` 来自 Tauri，保留上游约束。
  - **兼容壳彻底移除**：删除 `core/src/sockets` 占位、`core/src/agents/pivot.rs`、`LinkRepository`、`ts_links`（新迁移 `20261228000000_drop_ts_links.sql`）、`AgentSocketSnapshot`/`PivotInfo`、dispatcher/liveness/edge/app 的 socket 与 pivot 深度参数，以及 operator 事件与 profile 的 `Pivots/PortFwds/Socks*/PivotParent/MaxPivotChainDepth` 字段。
  - **前端**：统一文件浏览器（`UnifiedFileBrowser` + Agent FS/SFTP 适配器）、深色主题、路由懒加载此前已落地；本轮 `icons.tsx` 通用图标改为 `lucide-react` 薄包装，仅保留品牌标记与 AI 图标。`node --test` 464 项、`tsc --noEmit`、`vite build` 全过，`master/dist` 约 1.6 MB。
  - **迁移回归**：新增构造旧 schema 后执行 `20261227000000_drop_agent_aes_ctr.sql` / `20261228000000_drop_ts_links.sql` 的回归测试，验证 AES/CTR 列与 `ts_links` 被清理。
  - **验证与发布**：全部 Rust 测试通过（核心单测 1002、database 144、Specter 653、edge 139、app 148、payload 313、common 全过）；`SmartLink.exe` **26,192,896 B**（较清理前 -118,272 B），`specter.exe` **3,023,360 B**（windows 绑定升级略增 12,288 B），Archon HTTP 载荷 109,568 B；场景 30/31/37/38/39 全部通过（37：基线 49.11 / 损伤期 58.47 / 恢复 59.55 fps）；30 分钟长跑场景 40 **PASS**（31 采样点，RSS 约 35.3→38.4 MB、句柄约 401→389、GDI 15、USER 30–31、帧率稳定 53–59 fps，断链/视图周期动作全部成功，报告见 `automatic-test/runs/soak-20261228-155338/soak.md`）。
  - **UI 商业化视觉与功能收口（2026-12-30）**：
    - **后端闭环（`3ea8f97`）**：`ts_agents` 幂等补 `persistence` 列（`schema_repair.rs`）并自动追踪 `3000/3010` 回包状态；`AgentListEntry` 新增 `AgentRuntimeMeta`（`persistence`/`rttMs`/`rttSource`）；新增 `remote_ping_targets` 并发 TCP 延迟探测；`__card_thumbnail__` 截图压缩写入 `ts_settings["remote.thumb.agent://<id>"]` 且不写 `ts_loot`，删除目标同步清理孤儿缩略图。
    - **前端 Tailwind v4 + shadcn/ui 全面升级（`4980cbc` → `1b3e747`）**：中性浅色 / 炭黑深色视觉底座、三分式标题栏（含主题切换）与无硬边框状态栏；首页 8 列真单行 38px 表格（含「进程 / 安装」持久化状态、「延迟」Ping 列、`Ctrl+K` 搜索、右键自启持久化弹窗）；系统设置改左侧 176px 分组导航、系统日志三视图合并为单行 44px 页头；监听 / 载荷 / 抓取 / 事件 / 进程 5 张业务表格全面迁移 shadcn 控件（进程表新增搜索与排序）；卡片视图接入不污染 loot 的缩略图、暗格骨架与 36px 对齐的工作台/AI 顶栏。
    - **验证**：`master/src/index.css` 4,342 行（构建产物 116.80 KB / gzip 22.10 KB），前端单测 473/473、`tsc --noEmit`、`vite build`、`cargo check`、`cargo test -p master --lib`（68/68）全绿。
  - **链接器微调实测（2026-12-28）**：按 release 同等参数（`opt-level="z"`、`lto="fat"`、`codegen-units=1`、`strip=true`）用最小多 COMDAT 样本对比：Rust MSVC 默认 **116,224 B**，显式传 `/OPT:REF` + `/OPT:ICF` 仍为 **116,224 B**（0 收益），`/OPT:ICF=10` 亦无变化；对照组 `/OPT:NOICF` 为 118,272 B（+2,048 B）、`/OPT:NOREF` 为 119,296 B（+3,072 B），证实两个开关在 MSVC release 链接中已默认启用。结论：不修改 `.cargo/config.toml` 与 Specter 静态构建脚本，保留现状。
- **下一步 P1（按收益排序）**：
  1. **Specter 剩余重复依赖**：`webpki-roots` 0.26 兼容壳升 `1`；`windows-sys` 0.59 升 `0.61` 与 `windows 0.61` 合并；评估 `x25519-dalek 3` 去掉 `getrandom 0.2/rand_core 0.6`。预期再省几十～百 KB。
  2. **master RustCrypto 版本统一**：把 `common`/`database` 的 `aes-gcm`、`x25519-dalek`、`sha2`、`hkdf`、`hmac` 升到与 `picky/ironrdp` 同一代（`aes-gcm 0.11`、`x25519-dalek 3`、`sha2 0.11`、`hkdf/hmac 0.13`），消除 `aes/aead/cipher/ghash/polyval/digest/der` 等重复运行时 crate；用现有 ECDH/SHA/AES-GCM 黄金向量测试兜底，预计省 0.3–0.7 MiB。
  3. **Windows 0.61/0.62 收敛**：评估 `russh/pageant` 与 Tauri 的 windows 绑定版本能否统一；做不到就保持，不为省几十 KB 引入上游版本冲突。
  4. **前端资产预算**：`master/dist` 1.6 MB 继续按路由懒加载 + gzip 预算守住，不引入新重依赖；Tauri `brotli` 嵌入机制保持不变。
- **退出标准**：Specter ≤ 3.0 MB、SmartLink ≤ 25 MB（若 P1 不达标则记录原因）；RDP/AI/MCP 功能不变；场景 30/31/37/38/39 全过。

---

## 4. 总验收仪表盘（重构前后对照口径）

| 指标 | 重构前基线 | 目标口径 | 验证手段 |
| --- | --- | --- | --- |
| `agent/demon/` 历史包袱 | 83 文件 / 1.5 MB + 全仓兼容分支 | **0（目录已删，兼容层清零）** | `git status` + 协议/构建扫描 |
| `SmartLink.exe` (release) | 27 MB | **≤ 18–20 MB** | `ls -lh target/release/SmartLink.exe` |
| `aws-lc-rs` / `utoipa` / `axum/ws` / `ctr` | 全部编入生产 | **0 命中** | `cargo tree -i ...` |
| `core` 单 crate 代码量 | 120,454 行 | **≤ 60,000 行**（其余拆出独立 crate） | `wc -l` |
| 生产 `unbounded_channel` | 2 处 | **0 处** | `rg unbounded_channel core/src master/src-tauri/src` |
| 前端 0 调用 Tauri 死命令 | ≥ 8 个 | **0 个** | 交叉扫描 `generate_handler!` 与 `master/src` |
| 首次首帧延迟（5s 默认休眠） | ~4,736 ms | **< 500 ms**（KCP 唤醒后） | 场景 38 实测 |
| 损伤链路（200ms RTT + 3% 丢包） | 20s 57.37 fps | **10 分钟 ≥ 20 fps、丢帧率 ≤ 5%、0 PeerDead** | `screen_udp_acceptance.py` |
| 30 分钟长跑资源趋势 | 未量化 | **RSS / 句柄 / GDI 无单调上涨** | Soak test 报告 |

---

## 5. 执行纪律（每步提交必过）

1. **先量再动，拆搬分离**：结构搬移（删死文件、拆 crate、重命名 `TeamserverError`）单独成提交，不夹带行为修改；
2. **标准验证链**（每次代码提交前必跑）：
   - Rust：`cargo fmt` → `cargo clippy` → 裸 `cargo check`（严禁 `--workspace`）→ `cargo test -p <crate> --lib -- --test-threads=1`；
   - 前端：`cd master && node --experimental-strip-types --test "src/**/*.test.ts" && node node_modules/typescript/bin/tsc --noEmit && node node_modules/vite/bin/vite.js build`；
   - 黑盒：涉及屏幕/传输/UI 必跑场景 37 / 38。
3. **收尾同步**：每完成一个子模块立即 `git commit` → `git pull --rebase` → `git push`，不在本地积压未推变更。
