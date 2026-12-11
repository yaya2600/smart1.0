# SmartLink v2 四线齐治与审计修复合流实施计划（v2.0 定稿版）

> 2026-11-30 合流更新：将原 **WP-0 ~ WP-5 四线齐治方案** 与 [AUDIT-V2-2026-11-29.md](file:///D:/claude/smart1.0/docs/refactor/AUDIT-V2-2026-11-29.md) 全部 **12 条 P0 / 24 条 P1 / 10 条 P2** 审计发现及 **3 处 WP-0 实证纠偏** 合并为一套唯一施工路线，不另起炉灶、不重复翻改同一批文件。

---

## 0. 已锁定原则与排期总览

### 硬性约束
1. **产品范围**：Agent / SSH / RDP / AI 四线全留；浅色灰蓝视觉基调不变（`--canvas: #edf2f9` / `--surface: #ffffff` / `--accent: #1f6fd9`）。
2. **先止血、再清场、后重构**：先把 12 条 P0 致命问题（密码明文落日志、远端拉本机剪贴板、切页签画面永久假死、工作台无法切回、AI 会话永久 400 等）在 **阶段 0** 清零，再推清垃圾与四线改造。
3. **切片红线**：全计划共 **24 刀**，每刀严格控制 **≤ 300 非空行**、配对应单测、过完整质量门后 `git push`。
4. **RDP 音视频与剪贴板**：默认开启、单路故障静默降级、绝不阻塞或拖垮主画面与键鼠。
5. **AI 面板宽度**：保持 `240px` 默认窄栏，增加 `240px / 380px / 全屏` 切换，收起时 CSS 隐藏不卸载。

### 总工期与里程碑预估

| 阶段 | 包含刀数 | 核心目标与吸收的审计项 | AI 协同推进耗时（人机配对） | 传统单人全职口径 | 阶段交付里程碑 |
|---|---:|---|---:|---:|---|
| **阶段 0 · P0 紧急止血** | **4 刀** | 清零全部 12 条 P0（`R1–R5/W1–W6/C1–C2/R14`） | **2.5–3.5 小时**（约 0.5 天） | 1.5–2 天 | **M0**：安全隐患清零、切页签不假死不粘键、工作台可正常切换 |
| **阶段 1 · WP-0 全仓清场** | **3 刀** | 清 ~56 MB 物理垃圾、6 个僵尸命令、死前端文件、拔除 `kb/` 4,329 行死代码 | **1.5–2.5 小时**（约 0.5 天） | 1–1.5 天 | **M1**：仓库彻底瘦身、`index.css` 冻结、零死路由/僵尸命令 |
| **阶段 2 · WP-1 实时推送底座** | **4 刀** | 干掉 SSH/会话/Agent终端/Agent屏幕 4 处高频轮询 + `T1/W11/W13/W15/C3` | **3–4 小时**（约 0.5–1 天） | 2–2.5 天 | **M2**：全栈事件/推流驱动，低延迟零空转 |
| **阶段 3 · WP-2 AI 焦点打通** | **3 刀** | 焦点 Store + AI 不卸载与切档 + 动态工具裁剪 + `W17/T3` | **2–3 小时**（约 0.5 天） | 1.5 天 | **M3**：AI 实时感知当前主机，工具噪音减半 |
| **阶段 4 · WP-3 打穿 SSH** | **3 刀** | 终端搜索/缩放/重连 + 统一文件浏览器 SFTP + `W16/T2/P2-6` | **2.5–3.5 小时**（约 0.5–1 天） | 1.5–2 天 | **M4**：SSH 终端 + SFTP 达到日常主力可用度 |
| **阶段 5 · WP-4 打穿 Agent** | **3 刀** | Agent 终端补全/历史搜 + 迁移统一文件浏览器 + `W18/C4/P2-2` | **2.5–3.5 小时**（约 0.5–1 天） | 1.5–2 天 | **M5**：Agent 控制台与 SSH 视觉/交互完全统一 |
| **阶段 6 · WP-5 拆瘦与锁死** | **4 刀** | 拆瘦 `RdpCanvas` / `session.rs` / `run.rs` + 收清剩余 P1（`R6–R13/W7–W14/C5–C7`）+ 六项真机回归 | **3.5–5 小时**（约 1 天） | 2.5–3 天 | **M6**：无上帝文件、RDP 六项真机门禁全绿、产 Release 包 |
| **合计** | **24 刀** | **12 P0 + 24 P1 + 10 P2 + WP-0~WP-5 全闭环** | **约 17–25 小时（3–5 个工作日）** | **11–14 个工作日** | 完整交付 `SmartLink.exe` |

> 说明：**AI 协同推进**按每刀 30–60 分钟（改码 + 写单测 + `cargo fmt/clippy/check/test` + `pnpm build` + 提交推送）估算；若穿插真机 RDP/SSH 实测排障，额外预留 0.5–1 天机动窗口。**第 1 天内即可完成 M0 + M1（全部 12 条 P0 止血 + 清理 4,300+ 行死代码）**，体验立刻上台阶。

---

## 阶段 0：P0 紧急止血（4 刀 · 优先于一切重构）

### S0.1 · ✅ 已完成（2026-11-30）· RDP 后端安全与稳定性止血（吸收 `R1`, `R2`, `R3`, `R4`, `R14`, `P2-3`）
- **改动文件**：`core/Cargo.toml`、`core/src/remote/rdp/{client.rs,clipboard.rs,session.rs}`、`core/examples/clipboard_probe.rs`、`master/src-tauri/src/commands/system_clipboard.rs`
- **具体内容**：
  1. `R1`：`client.rs` 新增 `InputSummary` 脱敏计数摘要，不再记录 `Text` 原文与明文按键序列，`INFO` 只记类别计数，纯 `MouseMove` 降 `debug!`；`session.rs` 对输入命令与纯移动恢复 `debug!` 门控；去除魔数 `24`。
  2. `R2`：移出 `core/Cargo.toml` 的 `arboard` 依赖与 `clipboard.rs` 的系统剪贴板直读；`flush_cliprdr_actions` 在未显式推入文本时通告空格式表 `&[]` 完成 `Ready` 握手；同步更新 `clipboard_probe.rs` 消除 `arboard` 引用。
  3. `R3`：`session.rs` 新增 `RDP_HANDSHAKE_TIMEOUT = 20s` 与 `run_with_handshake_timeout`，整段握手超期返回 `RDP_CONNECT_FAILED`。
  4. `R4`：`session.rs` 新增 `validate_server_desktop_size`（`200..=8192`），在握手定稿与重建激活（`reactivate_stage`）两处拦截越界尺寸，防止 ~16 GiB OOM。
  5. `R14`：`system_clipboard.rs` 增加 `MAX_CLIPBOARD_BYTES = 4 MiB` 读写上限，并改传 `text.as_str()` 消除重试循环克隆。
  6. `P2-3`：移除 `session.rs` X224 双解码探针与正常断开误报。
- **验收**：`cargo fmt --all -- --check`、`cargo check`、`cargo clippy -p smartlink-core --lib`、`cargo clippy -p master --lib --tests` 全部 0 错 0 告警；`smartlink-core` 2414 passed（+3）、`master` 76 passed（+1）。

### S0.2a · ✅ 已完成（2026-11-30）· 工作台切页签、关闭与隐藏态止血（吸收 `W2`, `W3`, `W4`）
- **改动文件**：`master/src/lib/{workbenchTabs.ts,workbenchTabs.test.ts}`、`master/src/components/remote/useRemoteSessions.ts`、`master/src/components/workbench/Workbench.tsx`、`master/src/pages/ai/overview/{useDockController.ts,index.tsx}`
- **具体内容**：
  1. `W2`：`useDockController` 新增 `selectSessionTab`（清 `agentTab`），`Workbench` 新增 `onSelectSessionTab` 与 `parseWorkbenchTabKey`，点击 SSH/RDP 页签立即切回。
  2. `W3`：`closeAgent` 改用 `resolveAgentTabAfterClose` 不再误关会话坞，交由 `Workbench` 统一按真实零标签收起；`overview/index.tsx` 向 `Workbench` 透传 `active={dock.open}` 并向下门控 `SessionPane` / `AgentPane`。
  3. `W4`：`Workbench` 隐藏（`!active`）时复位 `hadTabRef`、`sessionId === null` 时复位 `consumedRef`，`useRemoteSessions` 暴露 `refresh()` 在新会话到达时立刻拉快照，`shouldAutoCloseDock` 校验 `pendingSessionId === null`。
- **验收**：`src/lib/*.test.ts` 399 passed / 0 failed（+3 新单测）；`tsc --noEmit` 0 错误；`vite build` 成功。

### S0.2b · ✅ 已完成（2026-11-30）· RDP 三通道防泄漏 + 音视频/矩形校验 + 粘键止血（吸收 `R5/W1`, `W5`, `W6`）
- **改动文件**：`core/src/remote/rdp/audio.rs`、`core/src/remote/rdp_registry.rs`、`master/src-tauri/src/commands/remote_session.rs`、`master/src/components/remote/RdpCanvas.tsx`、`master/src/components/remote/rdp/{rdpRenderer.ts,frameProtocol.ts,rdpAudio.ts,clipboard.ts}`、`master/src/lib/rdpGuards.test.ts`
- **具体内容**：
  1. `R5/W1`：后端 `RdpSlot` 为画面/音频/剪贴板维护三路单活代次 `watch::Sender<u64>`（`RdpStreamKind` + `begin_stream_attach`），新附着立即取消旧任务、`close()` 先取消再 `yield_now()` 释放 `Arc<RdpConnection>` 恢复优雅关闭；前端 3 条 `Channel` 补 `cancelled` 守卫与清理清空，`GlFrameSink`/`FlatFrameSink` 补 `disposed` 守卫防显存泄漏与序号抢跑。
  2. `W5`：前后端音频校验采样率 `8000..=192000` 与声道 `1..=8`（`audio.rs` + `rdpAudio.ts::parseWaveHeader` + `createBuffer` `try/catch`）；`frameProtocol.ts` 拦截零宽高帧/零宽高矩形/越界矩形；3 条 `Channel.onmessage` 全包 `try/catch`。
  3. `W6`：`ClipboardBridge` 补 `onPasteCancel` 与跨 `await` 活跃检查；`RdpCanvas` 修复 macOS `Cmd+V` 按 `physicalIsCtrl` 判释放、不吞 `Meta*` keyup、空桥不毒化状态、宽限期内重按 `Ctrl` 复位标记；新增 `pressedKeysRef` 在失焦/切页签/切会话/卸载统一补释键鼠。
- **验收**：`cargo fmt --all -- --check`、`cargo clippy -p master --lib --tests` 0 告警；`smartlink-core` RDP 65 passed（+2）；`master` 76 passed；前端 `src/lib/*.test.ts` 402 passed（+3）、`tsc --noEmit` 0 错误、`vite build` 成功。

### S0.3 · ✅ 已完成（2026-11-30）· AI 会话落盘损坏与无供应商启动崩溃止血（吸收 `C1`, `C2`）
- **改动文件**：`core/src/ai/run.rs`
- **具体内容**：
  1. `C1`：新增 `strip_trailing_unpaired_tools`（剥离取消/超时/上限中断留下的末尾未闭合 `Assistant(ToolUse)` 及半截 `ToolResult`）与 `trim_session_messages`（统一走 `context_bridge::back_off_to_tool_boundary` 裁剪，不再裸切出孤儿 `ToolResult`），由 `remember_session` 统一调用。
  2. `C2`：`AiRuntime::from_profile_with_base_dir` 仅当 `!config.base_url.trim().is_empty()` 才合成旧版 `"default"` 单供应商；空供应商且空 `base_url` 时返回禁用态（`disabled_reason = Some("尚未配置 AI 供应商")`），避免存在 `RC_AI_API_KEY` 环境变量时崩溃启动。
- **验收**：`cargo fmt --all -- --check`、`cargo clippy -p smartlink-core --lib`、`cargo check` 零告警通过；`smartlink-core` `ai::` 350 passed / 0 failed（+3 新单测）。**至此阶段 0（全部 12 条 P0）达成里程碑 M0。**

---

## 阶段 1：WP-0 全仓清场与死代码减负（3 刀 · 已按 11-29 实证纠偏）

### WP-0.1 · ✅ 已完成（2026-11-30）· 物理垃圾清场 + 过期文档精简 + `AGENTS.md` 对齐
- 已清理磁盘垃圾：`.tmp/`、`backup/`（~54.8 MB）、`profiles/{autotest,havoc}.yaotl.bak`、`master/src-tauri/icons/_backup_old/`、`target/` 顶层 25 个非 Cargo 杂文件；
- 已 `git rm` 10 份过期历史文档与 `core/examples/{clipboard_probe,rdp_probe,rdp_resize_probe}.rs` 3 个手写探针；
- `.gitignore` 补齐全局 `*.bak`（`.tmp/` 已存在）；对齐 `AGENTS.md`（修正当前 6 主导航页、去掉已删 `RULES-AUDIT-2026-11-19.md` 引用、去除 `--profile` 过时描述）。

### WP-0.2a · ✅ 已完成（2026-11-30）· 前端死文件、7 个 Socket Relay 死模块与 6 个僵尸 Tauri 命令清除（吸收 `P2-1`）
- 已把 `targetDisplayTitle`/`formatLastUsedLabel` 迁至 `master/src/lib/remoteApi.ts` 并更新 `OverviewRemoteDialogs.tsx`/`RemoteTargetRow.tsx`，随后整删 `TargetList.tsx`、`ProcessListDialog.tsx`、`connectionInfo.ts`、`pages/AiChat.tsx`；
- 已整组删除 7 个无入口 Socket Relay 前端文件（`SocketRelayDialog.tsx`、`RportfwdPanel.tsx`、`SocksRelayPanel.tsx`、`RelayListShell.tsx`、`useRelayController.ts`、`socketRelayForm.ts`、`socketsApi.ts`）与对应单测 `socketsApi.test.ts`，同步清理 `commands.ts` 中 8 个已无前端调用方的 `socks*/rportfwd*` 封装；
- 已删除 6 个僵尸 Tauri 命令（`payload_import`、`payload_build_script`、`payload_save_build_script`、`remote_ssh_exec`、`remote_test_connection` [同步消除 L5 `TcpStream` 越层]、`remote_frame`）并同步移除 `lib.rs` 注册与 `CMD.remoteFrame` / `remoteApi.frame`。

### WP-0.2b · ✅ 已完成（2026-11-30）· 双轨路由清理、目录归位与 `index.css` 冻结
- 已移除 `App.tsx` 中 `/remote`、`/terminal`、`/files`、`/screen` 独立双轨路由（补齐 `* → /` 兜底重定向），删除已失活的 `pages/Files.tsx` 与 `lib/screenTarget{,.test}.ts`，并清除 `Terminal` / `TerminalHeader` / `Screen` / `ScreenHeader` / `FileBrowser` / `ProcessPanel` 的 `embedded` 与独立选人分支；
- 已将 `pages/ai/overview/` 19 个总览文件迁回 `pages/overview/`、`AiOverviewPanel.tsx` 归位至 `pages/ai/AiOverviewPanel.tsx`，将 `pages/events/{EventTable.tsx,eventView.ts}` 并入 `pages/logs/`；
- 已在 `master/src/index.css` 顶部确立「只删不增」冻结规约，清除 `.term-agent-picker` 与 Socket Relay 死样式块（净减 96 行）。

### WP-0.3 · ✅ 已完成（2026-11-30 · 达成里程碑 M1）· 拔除运行期失活的 `core/src/ai/kb/` 整树与 `distill/`（净卸 ~5,500 行）
- **实证纠偏执行**：已整删 `core/src/ai/kb/`（9 文件）+ `core/src/ai/tools/knowledge.rs` + `run.rs` 启动阻塞建库线程与 `kb_store`/`knowledge`/`session_knowledge` 死字段；
- **保留活跃主干**：`core/src/ai/knowledge.rs`（1,117 行）与 `core/src/ai/risk.rs`（399 行）原样保留，旧提示词调用 `knowledge_search` 仍经 `alias_knowledge_args` 转发至 `memory::run_search`；
- **已整套摘除**：已删除 `master/src/pages/ai/distill/`（6 文件）、`master/src/lib/ai/distill/`（3 文件）、`components/AiDistillDialog.tsx` 兼容壳及 `Dock`/`AiPanel`/`ChatBody`/`HeaderBar`/`index.css` 中全部蒸馏 UI 入口与样式。

---

## 阶段 2：WP-1 实时推送底座（4 刀 · 全面干掉高频轮询）

1. **WP-1.1 · ✅ 已完成（2026-11-30）· SSH PTY 原始字节推流 + 建连超时**（吸收 `T1`, `W15`）
   - `core/src/remote/ssh_pty.rs` 已加 `broadcast` 实时推送、`watch` 代次取消、`subscribe()` 锁内零缺口历史重放与 `catch_up()` Lagged 回补，并为建连/认证/开通道/PTY/shell 补齐全链路 `tokio_timeout`（`T1`）；
   - L5 已新增 `remote_ssh_attach`（Tauri `Channel` 二进制流）与 `remote_ssh_write_utf8`（直传 UTF-8）；
   - 前端 `SshTerminal.tsx` 已删除 50ms 轮询与 Base64 编解码，引入 `sshTerminalSize.ts` 护栏根除隐藏挂载发送假 `24×80` 与 resize 失败不重试（`W15`）。
2. **WP-1.2 · ✅ 已完成（2026-11-30）· 远程会话 `remote:sessions` 事件推送**（吸收 `W11`, `W13`, `P2-7(seenIdsRef)`）
   - `RemoteManager` 已加 `watch::Sender<u64>` 变更版本号与 `subscribe_changes()`；`events.rs` 新增 `remote:sessions` 推送桥（状态跃迁即刻推送 + 有会话时每 5s 被动掉线/终态回收对账，无变化不发）；
   - 前端 `events.ts` / `useRemoteSessions.ts` / `Workbench.tsx` / `workbenchTabs.ts` 已删除 1s 轮询、`hadTabRef`、`seenIdsRef`，改用事件驱动 + 乐观关闭防闪回（`W13`）+ `pendingSelectId` 锁定新建会话选中态（`W11`）。
3. **WP-1.3 · ✅ 已完成（2026-11-30）· Agent 终端改 `agent:event` 事件驱动**
   - `useTerminal.ts` 已订阅 `agent:event`（配合 `terminalEventMatch.ts` 按 `demon_id` 精确匹配 + 80ms 防抖 + 在途补拉标记），删除 1500ms 高频轮询，只留 15s 低频对账（后台自动暂停）。
4. **WP-1.4 · ✅ 已完成（2026-11-30 · 达成里程碑 M2）· Agent 屏幕流 `Channel` 推流 + KCP 队列背压**（吸收 `C3`, `P2-4`）
   - `FrameSink` 已加单槽 `watch` 订阅与重复挂接代次取消；L5 新增 `screen_stream_attach`；前端 `useScreenStream.ts` 删除 33ms/150ms 轮询切用 Tauri `Channel` 推流；
   - `screen_udp.rs` 新增 `drain_kcp_to_queue` 仅在 `sender.capacity() > 0` 时 `session.recv()` 施加 KCP 自然背压（`C3`），且致命 `recv_from` 错误分支改为 `break` 以确保执行尾部 KCP worker drain（`P2-4`）。

---

## 阶段 3：WP-2 工作台焦点打通 AI 副驾 + 动态工具裁剪（3 刀）

1. **WP-2.1 · ✅ 已完成（2026-11-30）· 统一工作台焦点 Store + `AgentPane` 透传 `active`**（吸收 `W17`）
   - 新增 `workbenchFocusStore.ts`（含单测 `workbenchFocusStore.test.ts`），`Workbench.tsx` 实时同步当前 Agent / SSH / RDP 焦点至 `AiPanel` 上下文 chip（携带结构化 `protocol`/`agentId`/`sessionId`）；
   - `AgentPane.tsx` 已向 `FileBrowser` 与 `ProcessPanel` 透传 `active`，`FileBrowser` 仅在 `active` 时上报选中文件，根除后台页签抢改 AI 上下文（`W17`）。
2. **WP-2.2 · ✅ 已完成（2026-11-30）· AI 面板隐藏不卸载 + 240/380/全屏切换 + 工具结果一键跳会话**
   - 保持默认 `240px`，新增 `380px` 舒适档一键切换按钮（`panel.ts` `nextAiPanelWidth` + `Dock.tsx`）；收起改为 `display: none` 保留草稿、滚动位置与轨迹展开态；
   - `ToolTrail.tsx` 新增 `extractToolSessionTarget` 与「切到会话」按钮（经 `toolJumpTarget.ts` 跨路由跳回首页工作台并聚焦目标 Agent / SSH / RDP 会话）。
3. **WP-2.3 · ✅ 已完成（2026-11-30 · 达成里程碑 M3）· 后端按焦点动态裁剪 AI 工具集 + 预算设置先验后写**（吸收 `T3`）
   - `core/src/ai/tools/mod.rs` 已新增 `ToolScope`、`infer_tool_scope`、`definitions_for_scope`，并接入 `agent_loop.rs` 与 `run.rs`（单一协议焦点下裁掉无关协议工具、指令跨协议提及自动放宽 `Full`，执行层全量兜底）；
   - `master/src-tauri/src/commands/ai_settings.rs` 已改为先校验 `parse_budget` 再落库/删密钥，且 `ai_settings_get` 与 `app/src/core/boot/mod.rs` 遇 `InvalidPersistedValue` 告警回落默认不锁死（`T3`）。

---

## 阶段 4：WP-3 打穿 SSH（3 刀）

1. **WP-3.1 · ✅ 已完成（2026-11-30）· SSH 终端顺手交互 + 全屏快捷键修复**（吸收 `W16`）
   - 新增 `sshTerminalInteraction.ts` + `.test.ts`，在 `SshTerminal.tsx` 落地选中即复制 / 右键复制粘贴（走 `system_clipboard` 命令兜底浏览器 API）、`Ctrl+Shift+C/V/F` 终端内搜索浮条、`Ctrl+=/−/0` 字号缩放（同步重报 PTY 尺寸）与 URL 链接识别点击复制；
   - `useDockController.ts` 已修 `closeDock` 复位 `full=false`、`Ctrl+Shift+F` 坞未打开时忽略、命中时 `stopPropagation()` 不穿透 RDP 且放行 `.xterm-helper-textarea`（`W16`）。
2. **WP-3.2 · ✅ 已完成（2026-11-30）· SSH 断线检测与一键重连**
   - `remote_ssh_attach` 在 PTY 推流自然结束时同步标记会话 `Failed` 并下发 0 字节 EOF 哨兵帧；
   - 新增 `sshReconnect.ts` + `.test.ts`（目标反查 + 回滚暂存），`SshTerminal.tsx` 顶栏浮出「连接已断开 · 重新连接」，复用 `targetId` 平滑接管标签、自动清理旧断线标签并保留历史回滚。
3. **WP-3.3 · ✅ 已完成（2026-11-30 · 达成里程碑 M4）· 统一文件浏览组件（先接 SFTP）+ SFTP 凭据与兼容修复**（吸收 `T2`, `P2-6`）
   - 新增 `RemoteFileExplorer.tsx` + `remoteFileExplorer.ts` + `.test.ts`（支持 POSIX/Windows 面包屑、目录优先列排序、即时文件名过滤、进度条），已将 `SftpBrowser.tsx` 迁入统一组件；
   - `core/src/remote/sftp.rs` 已修 `close()` 无条件清除 `pending` 凭据防内存泄漏、`open()` 建连成功后再消费 `pending` 并按 `session_id` 串行（失败可重试、并发不误报 `NotOpen`，`T2`），`write_chunk` 的 `file.sync_all()` 忽略 `OpUnsupported`（`P2-6`），并补齐 3 条单测。

---

## 阶段 5：WP-4 打穿 Agent 控制台（3 刀）

1. **WP-4.1 · ✅ 已完成（2026-11-30）· Agent 终端命令补全、历史模糊搜与快捷交互**
   - 新增 `agentTerminalAssist.ts` + `.test.ts`，在 `Terminal.tsx` / `TerminalFooter.tsx` 落地按 Agent 家族（Windows/Linux）的 Tab 命令补全弹层、`Ctrl+R` 历史模糊搜索与按 Agent 本地持久化历史、单条长输出一键折叠/复制与「发给 AI」快捷动作。
2. **WP-4.2 · ✅ 已完成（2026-11-30）· Agent 文件管理迁移统一组件 + 下载 `.part` 清理与 `local_fs` 异步化**（吸收 `C4`, `P2-2`, `W18`）
   - `RemotePane.tsx` 已迁移复用统一 `RemoteFileExplorer`（兼容 Agent 路径跳转、多选下载与分页，共享面包屑/排序/过滤）；
   - `DownloadTracker` / `filesystem/download.rs` / `transfer/control.rs` 已修并发超限/取消/`Remove` 清理 `.part`、`start` 循环排空防 TOCTOU 与 `append` 校验 `spool_path` 一致性（`C4`）；
   - `master/src-tauri/src/local_fs.rs` 全部 5 个本地文件命令已迁入 `spawn_blocking`（`P2-2`）；
   - `OverviewActivity` / `useDockController` / `overview/index.tsx` / `useOverviewData` / `emptyStateContent` / `useRowActions` 已修挂载重写 `localStorage`、筛选隐藏置顶目标、关坞清理 `connectedTargetId`、加载空态误判与双击锁（`W18`）。
3. **WP-4.3 · ✅ 已完成（2026-11-30 · 达成里程碑 M5）· Agent 屏幕页视觉与状态条对齐**
   - `ScreenHeader.tsx`、`ScreenStage.tsx`、`ScreenFooter.tsx` 与 `Screen.tsx` 已统一至 shadcn/ui `Button` + Lucide 图标规格与等宽数字状态条，移除裸 HTML 错误重连按钮并同步推流注释。

---

## 阶段 6：WP-5 RDP 解耦 + 上帝文件拆瘦 + 回归锁死（4 刀）

1. **WP-5.1 · ✅ 已完成（2026-11-30）· 拆瘦 `RdpCanvas.tsx`（1,015 行 → 94 行）+ 前端 RDP P1 全清**（吸收 `W7`–`W10`, `W12`, `W14`, `P2-7`）
   - 拆分为 `rdpKeyMap.ts`、`useRdpStreams.ts`、`useRdpInput.ts`、`useRdpResize.ts`、`useRdpPointer.ts` 五个独立模块；音视频与剪贴板默认开启、单路故障静默降级；
   - 已修 `AudioContext` `suspended` 丢块与积压丢新块防爆音回音（`W10`）、`GlFrameSink` 先建资源后绑监听与失败清理（`W12`）、IME `Process`/composing 放行与导航/功能键补全（`W8`）、光标轮询 `inFlight` + 32 槽 LRU、DPR 监听、resize 报错不串写新会话与 `CMD.remoteRdpResize` 收口（`W14`/`P2-7`）、卸载先补松键再撤 rAF。
2. **WP-5.2 · ✅ 已完成（2026-12-10）· 拆分 `core/src/remote/rdp/session.rs`（1,595 行 → 156 行）+ RDP 后端 P1 全清**（吸收 `R6`–`R13`, `P2-7`）
   - 拆分为 `session/{handshake,channels,loop_drive}.rs` 三子模块；
   - 已修丢脏矩形置位 `force_full_frame` 与帧泵按需整屏快照 + `select!` 指针排空去 1ms 空睡/每帧 8MB 克隆（`R6`）、循环外 `interval` 替 `sleep` 防饿死 `drive_timeouts`（`R7`）、`CLIPRDR` `need_announce && ready` 门控 + `VecDeque` 应答队列 + `Full`/`Closed` 日志区分（`R8`）、`resize()` 不提前改本地视口（`R9`）、同目标去重按 `port`+忽略大小写与复用校用户名（`R10`/`P2-7`）、`Wheel::delta_y` 浮点四舍五入钳位反序列化（`R11`）、`apply_rect` 按源宽步长裁切与 `to_wire` 截断/全量预留（`R12`）、`WRITER_DRAIN_TIMEOUT=250ms` 与 `reactivate_stage` `close_rx` 取消（`R13`）及过时注释修正（`P2-7`）。
3. **WP-5.3 · ✅ 已完成（2026-12-10）· 拆分 `core/src/ai/run.rs`（3,618 行 → 2,000 非空行 + 3 子模块）+ AI 后端 P1 全清**（吸收 `C5`–`C7`, `P2-5`, `P2-7`）
   - 拆分为 `run/{event_sink,run_handle,prompt_assembly}.rs`（137 / 570 / 469 非空行）；
   - 已修硬裁/字节裁绝不落到孤立 `ToolResult` 且 `back_off_to_tool_boundary` 回退到普通 `User` 边界防 Anthropic 400（`C5`）、`backfill_after` 读库前 `flush_events` + 中间序号空洞检测 + 终态事件带超时 `send` + `from_record` 按首条事件推导 `events_min_seq` + 每小时周期 `prune_events`（`C6`）、`RunHandle::cancelled()` 改 `watch::channel(false)` + `send_replace(true)` 多等待者可靠唤醒 + token 估算偏差计入 `cached_input_tokens` + Anthropic 流式解析 `cache_read_input_tokens` / `cache_creation_input_tokens`（`C7`）、`schema_repair::run` 建索引前校验表存在（`P2-5`）及 `plan_satisfied` 过期注释修正（`P2-7`）。
4. **WP-5.4 · ✅ 已完成全量自动化回归与真机实测验收（2026-12-10 ~ 2026-12-11 · 全面达成里程碑 M6）**
   - **全仓全面体检与收口优化（2026-12-10 ~ 2026-12-11 复检收口）**：
     - **清零全部 L5 越层直连 DB/仓储（审计 P2-1 闭环）**：在 `smartlink-app` 新增 `app/src/core/ai_settings.rs`（`load_effective_ai_budget` / `load_ai_settings` / `save_ai_settings`）与 `app/src/core/remote_targets.rs`（远程目标 CRUD / 单条查询 `get_remote_target` + 凭据保管与旧凭据清零），并在 `Core` 暴露 `mcp_hub()`；`master/src-tauri/src/commands/{ai_settings,mcp,remote,remote_session}.rs` 全部下沉经 `Core` 调用，全 L5 壳（`master/src-tauri/src/`）经检索确认 `.db` / `sqlx::` / `.remote_targets` / `.remote_vault` **0 残留**；另新增 `RdpError::message()` 消除 `app/src/core/dispatch/remote_rdp.rs` 重复拼接错误码前缀，并修正 `commands/remote_session.rs` 过期音频注释；
     - **优化 AI 事件补拉热路径**：`core/src/ai/run/run_handle.rs` 的 `backfill_after` 对已追平游标（`seq >= min_seq && seq + 1 >= next_seq`）直接返回空，避免前端每次拉取触发无意义 `flush_events()` 与 SQLite 查询，并补单测 `backfill_after_at_latest_cursor_returns_empty_without_false_expired`；
     - **修复遗留集成测试、全仓 `--lib --tests` Clippy 清零 & 零 Node 依赖 CDP 助手**：修复 `core/tests/remote_input_encoding.rs` 过期坐标协议断言（8/8 通过），清零 `smartlink-core`、`smartlink-edge`、`smartlink-app`、`master`、`red-cell-common`、`ai-core` 六个 crate 的 `--lib --tests -- -D warnings` 全部 19 条测试告警；新增纯标准库 Python CDP 助手 `automatic-test/lib/invoke_cdp.py` 与 `resolve_cdp_runner()`，使场景 35/36/37 无需本机 Node.js 即可运行；
   - **全仓单测与集成测试全绿**：`smartlink-core` 单测 2,410 passed + 集成测试 12 套件 129 passed、`red-cell-common` 685 passed、`smartlink-edge` 167 passed、`smartlink-app` 111 passed、`master` 76 passed、`ai-core` 54 passed（Rust 合计 **3,632 passed / 0 failed**）；`automatic-test/test.py --unit` **504 passed / 0 failed**；`cargo fmt --all -- --check`、`cargo clippy -p smartlink-core -p smartlink-edge -p smartlink-app -p master -p red-cell-common -p ai-core --lib --tests -- -D warnings` 均 0 错 0 告警；
   - **Release 产物**：`cargo build --release -p master --features custom-protocol` 产出 `target/release/SmartLink.exe`（34.98 MB / 36,674,560 B，SHA-256 `85D3B47648015B9F1E0C4B5205A28F49094305394292215CD5BC229A9C1A9936`，嵌入 WP-5.1 最新 `master/dist`，自 WP-5.1 以来 `master/src` 零改动）；
   - **黑盒自动化场景全套回归（Release `SmartLink.exe`）**：
     - 场景 30（单 exe 启动与回收）：**PASSED（1.2s）**，WebView2 加载 `http://tauri.localhost/`；
     - 场景 31（Specter agent 回连与 checkin）：**PASSED（3.3s）**，listener 19200 `ESTABLISHED=1`、`ts_agents=1`、稳态 CPU `7.0%` / RSS `46.6 MB`；
     - 场景 35（本机 ECDH + KCP 2515 下载 512 KB）：**PASSED（6.7s）**，2515 派发 5 条 / 524,368 B，SHA-256 逐字节一致；
     - 场景 36（跨机 WIN2025 `10.10.10.57` KCP 2515 下载 512 KB）：**PASSED（33.5s）**，靶机 Specter 经真实网卡回连并传回 524,368 B，SHA-256 逐字节一致；
     - 场景 37（屏幕流 2601 出帧 + 10s 断链恢复）：**PASSED（40.6s）**，基线 `19.56 fps` → 断链 10s 零转发 → 恢复 `19.33 fps`，`malformed_delta=0`；
   - **真机 RDP 六项交互门禁（WIN2025 `10.10.10.57:3389`）+ 真机 SSH/SFTP（`10.10.10.10:22` U-NAS Linux）全部实测通过（0 控制台异常）**：
     - ① **首帧 < 2s**：UI 双击目标行到 `RdpCanvas` 渲染 `1050×590` 真实画面仅 **0.89s**；
     - ② **切焦/切页签不粘键不假死**：含浮点滚轮（`120.5` / `-60.25`）键鼠批量输入 **2.3ms**，`blur` + 6 个主导航页（`#/`、`#/listeners`、`#/payloads`、`#/loot`、`#/logs`、`#/settings`）全遍历返回后输入 **3.9ms**，零假死零异常；
     - ③ **缩放无坐标偏移**：`remote_rdp_resize` `1280×720 → 1024×640` 后画布按比例同步更新（`1050×590` [16:9] → `1050×656` [16:10]），边界坐标 `(640,360)` / `(1279,719)` 无报错；
     - ④ **断线 3s 标失败可重连**：WIN2025 服务端执行 `tsdiscon 3` 主动踢断后 **0.95s** 标为 `failed`，随即 `remote_open` **0.14s** 建新会话并达 `ready`；
     - ⑤ **音视频与剪贴板默认开且单路不拖垮主画面**：INFO 日志证实 `CLIPRDR` 与 `RDPSND`（`static` + `dvc`）默认随会话协商并随关闭释放，`remote_rdp_clipboard_set` 后主画面稳定 `ready`；
     - ⑥ **同主机并发双击不互踢、不同端口不误杀**：并发双发 `remote_open` 返回同一 `[1, 1]`；新建同主机异端口 `10.10.10.57:3390` 建连超时失败时原 `3389` 会话保持 `ready`；
     - **附带真机 SSH + SFTP**：`10.10.10.10:22`（`root@U-NAS`）PTY 命令执行返回 `U-NAS / Linux`、SFTP 列 `/tmp` 与会话退出清理全链路通过，INFO 日志完整覆盖。

---

## 每次提交的质量门禁

```powershell
cargo fmt --check
cargo clippy --tests
cargo check
cargo test -p smartlink-core --lib -- --test-threads=1
pnpm --dir master run build
```
