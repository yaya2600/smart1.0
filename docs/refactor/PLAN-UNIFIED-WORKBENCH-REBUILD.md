# SmartLink v2 四线齐治详细实施方案（最终锁定版）

## 已锁定的设计决策

1. **产品范围**：C2 / SSH / RDP / AI **四线全留**，通过共用底座 + 单点打穿消除拼盘感。
2. **视觉基调**：**保持现有浅色灰蓝**（`--canvas: #edf2f9` / `--surface: #ffffff` / `--accent: #1f6fd9`），不换深色主题；重点治理布局散乱、组件不统一、6,211 行 `index.css` 巨石与 222 处裸 `<button>`。
3. **RDP 音频与剪贴板**：与画面/键鼠彻底解耦，**默认开启**，单通道失败静默降级并在状态条给出轻量提示，绝不阻塞或拖垮主画面与键鼠。
4. **AI 面板宽度**：尊重既有 `panel.ts:11` 的 `240px` 窄栏优先设定，不强改默认宽；新增快捷档位切换（`240px` 窄栏 / `380px` 舒适 / 全屏），收起时改 CSS 隐藏不卸载组件。
5. **推进顺序**：严格按 **WP-0 → WP-1 → WP-2 → WP-3 → WP-4 → WP-5** 串行打穿，每个子项严格控制在 **≤ 300 非空行**、配完整单测并过质量门后提交推送。
6. **减法铁律（基本功能保留，最大限度清垃圾）**：
   - **必须保留的基本功能**：① C2（Agent 管理 / 监听 / Payload 生成 / 交互终端 / 文件传输 / 进程 / 屏幕流 / 战利品 / 运行日志）；② SSH（交互终端 + SFTP 文件 + 目标管理）；③ RDP（画面 / 键鼠 / 缩放 / 光标 / 音频 / 剪贴板）；④ AI（对话 / 多 Provider / 工具调用 / Skills / MCP / 基础记忆 / 预算设置）。
   - **能删尽删的垃圾分三级清理**（见下方 WP-0 详单）：L1 确认死文件与工作区垃圾直接删；L2 未被调用命令、废弃独立页双轨分支与过期历史文档一并清；L3 高体积重影/过设计模块（双套知识库、蒸馏审批页、旧风险分级）经你勾选后整块拔除。

---

## 阶段一：WP-0 清理止血与全仓垃圾大扫除（3 个子会话）

### WP-0.1 L1 物理垃圾清场 + 文档精简与口径对齐
- **删除物理垃圾**：
  - 9 个 `.bak` 文件：`core/src/remote/rdp/{audio,client,dvc,session}.rs.bak`、`master/src/components/remote/{RdpCanvas.tsx.bak,rdp/clipboard.ts.bak,rdp/rdpAudio.ts.bak}`、`profiles/{autotest,havoc}.yaotl.bak`；
  - 根目录 `.tmp/`（22+ 个一次性 `patch-*.mjs` / `cdp-*.mjs` / `shot-*.png` / 日志）；
  - `backup/` 下旧 `.exe` 安装包与 `rdp-fix-20261129*` 临时备份；
  - `target/` 根目录散落的临时调试脚本与截图（`clip1~4.png`、`cur1.png`、`kbd1~2.png`、`ps1.png`、`dbq.py`、`patch_drive.py`、`rdpdrive.ps1`、`clippy-plain.txt`、`test-core.log`）；
  - `.gitignore` 补齐 `*.bak`、`.tmp/` 防止复发。
- **清理过期历史文档（32 份瘦身到只留现行有效文档）**：
  - 删除已过时/一次性的 v1 废案与阶段快照：`docs/PLAN-RUST-REWRITE.md`、`docs/PLAN-SMARTLINK-V1.md`、`docs/ROADMAP-v0.2.md`、`docs/AI-SIMPLE-PLAN.md`、`docs/AI-KNOWLEDGE-PLAN.md`、`docs/refactor/CHECKPOINT-24-EVIDENCE.md`、`docs/refactor/PROBE-REMOTE-2026-11-23.md`、`docs/refactor/RULES-AUDIT-2026-11-19.md`、`docs/refactor/FILETERM-ANALYSIS.md`、`docs/refactor/SCREEN-BOF-NOTRDP.md`；
  - 对齐 [AGENTS.md](file:///D:/claude/smart1.0/AGENTS.md) 与当前真实路由（去掉已下线 `scripts` 页与已废除 `--profile` 描述）。
- **验收标准**：`git status` 干净零 `.bak`；`cargo check` 与 `pnpm --dir master run build` 绿灯。

### WP-0.2 L1/L2 死代码、僵尸命令、双轨路由清理与 `index.css` 瘦身冻结
- **删除 0 引用死前端文件**（已逐文件全仓扫描确认）：
  - `master/src/components/ProcessListDialog.tsx`
  - `master/src/components/SocketRelayDialog.tsx`
  - `master/src/lib/connectionInfo.ts`
  - `master/src/pages/remote/TargetList.tsx`
  - 注：`master/src/pages/events/{EventTable.tsx,eventView.ts}` 经复核仍被 `pages/logs/EventPanel.tsx` 引用，不误删，顺手并入 `pages/logs/` 消除孤立目录。
- **清理 5 个前端零调用的僵尸 Tauri 命令**（核实测试依赖后移除）：
  - `payload_import`、`payload_build_script`、`payload_save_build_script`（`master/src-tauri/src/commands/payload_files.rs`）
  - `remote_ssh_exec`、`remote_test_connection`（`master/src-tauri/src/commands/remote_session.rs`；AI 侧 `remote.ssh_exec` 走派发层不受影响）
- **收敛双轨死路由**：
  - 去掉 [App.tsx](file:///D:/claude/smart1.0/master/src/App.tsx#L266-L275) 侧栏无入口的独立 `/terminal`、`/files`、`/screen`、`/remote` 路由及对应 `embedded?: boolean` 双模式兼容代码（统一只走工作台内嵌，砍掉冗余返回按钮与选人下拉）。
- **归位与 `index.css` 冻结瘦身**：
  - 将 `master/src/pages/ai/overview/` 迁回正位 `master/src/pages/overview/`；
  - 在 [index.css](file:///D:/claude/smart1.0/master/src/index.css) 顶部立「只删不增」冻结规约，并同步删掉被废弃弹窗/旧独立页/旧改版残留的死样式块。
- **验收标准**：`cargo check`、`pnpm --dir master run build` 与全量单测绿灯；`index.css` 与死文件净删减。

### WP-0.3 L3 高体积冗余模块瘦身（需你勾选确认后执行）
以下 3 块属于**“砍掉不影响四大基本功能，但能直接卸掉约 4,500+ 行重负”**的候选垃圾：
1. **双套 AI 知识库合并/裁剪**：仓库同时存在老版 `core/src/ai/knowledge.rs`（901 行）与新版 `core/src/ai/kb/`（**3,143 行**），功能高度重叠 → 建议保留更轻的一套或按你是否需要本地文档 RAG 决定去留；
2. **AI 蒸馏审批 UI & AI 统计页签**：`master/src/pages/ai/distill/`（510 行）+ `AiOverviewPanel`（仅全屏才看得见的管理面板）→ 如不需要手工审批“候选记忆”，直接砍掉前端页签与对应命令，保留简洁对话 + 基础记忆即可；
3. **旧风险分级残留**：`core/src/ai/risk.rs`（318 行）——单机单用户 AI 已彻底取消审批弹窗与只读白名单，核对仅用于日志/旧分类的话直接拔除，减少 `core/src/ai/` 认知负担。

---

## 阶段二：WP-1 实时推送底座（4 个子会话，全面取代高频轮询）

### WP-1.1 SSH PTY 原始字节推流（干掉 50ms 轮询 + Base64）
- **后端 L3**：[core/src/remote/ssh_pty.rs](file:///D:/claude/smart1.0/core/src/remote/ssh_pty.rs#L93-L129)
  - 常量：`const PTY_STREAM_BROADCAST_CAPACITY: usize = 256;`
  - `PtySession` 新增字段 `output_tx: tokio::sync::broadcast::Sender<Vec<u8>>`；
  - `run_read_loop` 收到 `ChannelMsg::Data` / `ExtendedData` 写入 `OutputBuffer` 后，调用 `let _ = session.output_tx.send(bytes.to_vec())`；
  - 新增 `SshPtyManager::subscribe(&self, session_id: u64) -> Result<(Vec<u8>, broadcast::Receiver<Vec<u8>>), SshError>`：在持有 `output` 短锁内先建 `subscribe()` 再拷贝当前缓冲快照，保证不丢首屏字节也不与实时流错序；
  - 保留原 `read(session_id, cursor)` 给 AI 工具 `remote_ssh_read`，零破坏。
- **壳层 L5**：[master/src-tauri/src/commands/remote_session.rs](file:///D:/claude/smart1.0/master/src-tauri/src/commands/remote_session.rs)
  - 新增 `#[tauri::command] pub async fn remote_ssh_attach(state, session_id: u64, on_data: Channel<InvokeResponseBody>) -> Result<(), String>`：先推初始快照，再循环 `rx.recv()` 发送 `InvokeResponseBody::Raw(chunk)`；发生 `Lagged` 时记 `warn!` 并继续接收；`on_data.send` 失败或通道关闭即退出任务并打 INFO 日志；
  - 新增 `#[tauri::command] pub async fn remote_ssh_write_utf8(state, session_id: u64, data: String)`（省去前端手写 Base64 编码）。
- **前端**：[SshTerminal.tsx](file:///D:/claude/smart1.0/master/src/components/remote/SshTerminal.tsx) + `master/src/lib/commands.ts`
  - 删除 `POLL_INTERVAL_MS = 50` 定时器与 `base64FromUtf8` / `base64ToBytes`；
  - 使用 `new Channel<ArrayBuffer>()` 挂载 `remote_ssh_attach`，收到即 `term.write(new Uint8Array(buf))`；输入直接发 `remote_ssh_write_utf8`。
- **测试用例**：
  1. `ssh_pty_subscribe_receives_snapshot_then_live_chunks_in_order`（单测）
  2. `ssh_pty_subscribe_closes_cleanly_when_session_dies`（单测）
  3. 实连 Linux SSH：打字无延迟、运行 `top` / `cat` 流畅、INFO 日志含附着/退出记录。

### WP-1.2 远程会话状态变更事件推送（干掉 1s 轮询与 `hadTabRef`）
- **后端 L3**：[core/src/remote/session.rs](file:///D:/claude/smart1.0/core/src/remote/session.rs#L112-L200)
  - `RemoteManager` 新增 `changed_tx: tokio::sync::watch::Sender<u64>`（每次 `open / set_ready / set_failed / close / reconcile` 递增版本号）；
  - 新增 `pub fn subscribe_changes(&self) -> watch::Receiver<u64>`。
- **壳层 L5**：[master/src-tauri/src/events.rs](file:///D:/claude/smart1.0/master/src-tauri/src/events.rs)
  - 新增 `REMOTE_SESSIONS_EVENT = "remote:sessions"` 桥接任务：监听 `core.remote.subscribe_changes()`，变更即调用 `core.remote_session_snapshot()` 并 `app.emit(REMOTE_SESSIONS_EVENT, views)`。
- **前端**：[useRemoteSessions.ts](file:///D:/claude/smart1.0/master/src/components/remote/useRemoteSessions.ts) + [Workbench.tsx](file:///D:/claude/smart1.0/master/src/components/workbench/Workbench.tsx#L142-L153)
  - 挂载时拉一次 `remoteApi.status()`，随后订阅 `"remote:sessions"` 推送；删除 `STATUS_POLL_INTERVAL_MS = 1000` 轮询和 `hadTabRef` 竞态补丁。
- **测试用例**：
  1. `remote_manager_notifies_on_open_ready_failed_close`（Rust 单测）
  2. `useRemoteSessions` 收到 `remote:sessions` 后立即过滤 `closed` 并同步列表（TS 单测）。

### WP-1.3 C2 终端输出改为 `agent:event` 事件驱动（干掉 1500ms 轮询）
- **现状复用**：[events.rs](file:///D:/claude/smart1.0/master/src-tauri/src/events.rs#L50-L75) 已实时推送 `agent:event`（含 `type: "AgentResponse"`, `demon_id`, `task_id`, `output`, `response_type`）。
- **前端**：[useTerminal.ts](file:///D:/claude/smart1.0/master/src/lib/useTerminal.ts)
  - 选中 Agent 时按 `cursor` 拉一次历史；
  - 订阅 `agent:event`，命中当前 `demon_id` 时立即调用一次增量拉取（带 80ms 合并防抖，避免突发多条回执并发打 IPC）；
  - 取消 1500ms 高频轮询，仅保留 15s 低频对账兜底（窗口不可见时暂停）。
- **测试用例**：
  1. `useTerminal` 收到匹配 `demon_id` 的 `agent:event` 立即刷新，不匹配则忽略（TS 单测）；
  2. 切换 Agent 后旧 Agent 延迟到达的事件被丢弃（TS 单测）。

### WP-1.4 C2 屏幕流改为 `Channel<InvokeResponseBody>` 推流（干掉 33ms 轮询）
- **后端 L3**：[core/src/frame_sink.rs](file:///D:/claude/smart1.0/core/src/frame_sink.rs#L45-L86)
  - `AgentChannel` 新增 `frame_tx: tokio::sync::watch::Sender<Option<Arc<ScreenFrame>>>`；
  - `store()` 覆盖 `latest` 时同步 `let _ = self.frame_tx.send(Some(Arc::clone(&arc)))`；
  - 新增 `FrameSink::subscribe(&self, agent_id: u32) -> watch::Receiver<Option<Arc<ScreenFrame>>>`（天然只留最新帧，消费慢自动跳旧帧不积压）。
- **壳层 L5**：[master/src-tauri/src/commands/screen.rs](file:///D:/claude/smart1.0/master/src-tauri/src/commands/screen.rs)
  - 新增 `#[tauri::command] pub async fn screen_stream_attach(state, agent_id: String, on_frame: Channel<InvokeResponseBody>) -> Result<(), String>`：有现成帧先发一帧，之后 `rx.changed().await` 直推 `InvokeResponseBody::Raw(encode_wire_frame(...))`；保留 `screen_frame` 兼容既有测试。
- **前端**：[useScreenStream.ts](file:///D:/claude/smart1.0/master/src/lib/useScreenStream.ts)
  - 删除 `POLL_INTERVAL_MS = 33` 拉取循环，改用 `Channel<ArrayBuffer>` 收到即解码，首帧超时缩短并实时统计 FPS。
- **测试用例**：
  1. `frame_sink_watch_delivers_latest_frame_without_backlog`（连写 10 帧，慢消费者只拿到最新帧，Rust 单测）；
  2. `screen_stream_attach` 通道断开后任务及时退出，无泄漏。

---

## 阶段三：WP-2 工作台焦点打通 AI 副驾 + 动态工具裁剪（3 个子会话）

### WP-2.1 统一工作台焦点 Store（让 AI 实时“看见”当前主机）
- **新增文件**：`master/src/lib/workbenchFocusStore.ts`
  - 维护 `ActiveFocus`（`none | agent | ssh | rdp`），提供 `setActiveFocus` / `getActiveFocus` / `useActiveFocus()`，并导出 `focusToAttachedContext(focus): AttachedContextItem | null`（映射到已有 `kind: "session" | "remote"` + 结构化 `payload`）。
- **接线点**：
  - [Workbench.tsx](file:///D:/claude/smart1.0/master/src/components/workbench/Workbench.tsx)：一级/二级标签切换、关闭工作台时同步写入 `workbenchFocusStore`；
  - [AiPanel/index.tsx](file:///D:/claude/smart1.0/master/src/components/AiPanel/index.tsx)：订阅 `useActiveFocus()`，自动合并进 `attachedContext`（允许用户在单轮发送前点 `×` 临时解绑本次目标）；
  - 保留 [FileBrowser.tsx](file:///D:/claude/smart1.0/master/src/pages/files/FileBrowser.tsx) 的文件上下文事件兼容。
- **测试用例**：`workbenchFocusStore.test.ts`（Agent / SSH / RDP 切换、关标签清空、转 `AttachedContextItem` 格式断言）。

### WP-2.2 AI 面板不卸载 + 窄/宽双档 + 工具结果一键跳会话
- **改动范围**：[master/src/lib/panel.ts](file:///D:/claude/smart1.0/master/src/lib/panel.ts)、[AiPanel/index.tsx](file:///D:/claude/smart1.0/master/src/components/AiPanel/index.tsx)、[App.tsx](file:///D:/claude/smart1.0/master/src/App.tsx#L287-L294)
  - 保留 `AI_PANEL_DEFAULT_WIDTH = 240`，新增 `AI_PANEL_COMFORT_WIDTH = 380`，面板顶栏提供一键切换「240 / 380 / 全屏」；
  - `open === false` 时由卸载改为 `display: none` 隐藏（不占宽，但保留焦点绑定、滚动位置与未发草稿）；
  - `ToolTrail` 中检测到 `remote_ssh_*` / `remote_rdp_*` / `agent_exec` 返回或携带会话标识时，提供「切到会话」按钮，通过回调唤醒工作台对应标签。
- **测试用例**：`panel.ts` 宽度档位切换与 clamp 单测。

### WP-2.3 后端按焦点协议动态裁剪 AI 工具集
- **改动范围**：[core/src/ai/tools/mod.rs](file:///D:/claude/smart1.0/core/src/ai/tools/mod.rs#L184)、[core/src/ai/run.rs](file:///D:/claude/smart1.0/core/src/ai/run.rs#L2405-L2480)
  - 新增枚举 `pub enum ToolScope { All, Agent, Ssh, Rdp }`（每项中文注释）与纯函数 `pub fn infer_tool_scope(attached: &[AttachedContext], instruction: &str) -> ToolScope`：
    - 当 `attached` 含 `session`（Agent）且指令未跨协议提及 `ssh`/`rdp`/`sftp`/`mcp` → `ToolScope::Agent`；
    - 当 `attached` 含 `remote` 且 `payload.protocol == "ssh"` 且未跨协议提及 `rdp`/`agent`/`demon` → `ToolScope::Ssh`；
    - 当 `attached` 含 `remote` 且 `payload.protocol == "rdp"` 且未跨协议提及 `ssh`/`sftp`/`agent` → `ToolScope::Rdp`；
    - 其余情况（无焦点、跨协议指令、提到 MCP/Skill 管理）→ `ToolScope::All`（零死锁兜底）。
  - 新增 `pub fn definitions_for_scope(scope: ToolScope) -> Vec<ToolDefinition>`：
    - 常驻基础工具（10 个）：`memory_search/write/forget`、`knowledge_search`、`result_read`、`skill_list/read`、`remote_list`、`remote_session_list`、`workspace_read_file`；
    - `Agent` 追加：`agent_exec`、`file_transfer`、`agent_kill`、`listener_control`、`screen_read`、`screen_plan`、`smartlink_api`；
    - `Ssh` 追加：`remote_ssh_*`、`remote_sftp_*`、`remote_session_close`；
    - `Rdp` 追加：`remote_rdp_*`、`screen_plan`、`remote_session_close`；
    - `All` 返回全量。
  - 在 `run.rs` 打一条 INFO 日志：`info!(%run_id, ?scope, tool_count = tools.len(), "AI run 按焦点裁剪工具集")`。
- **测试用例**（5 组单测）：Agent 聚焦裁剪、SSH 聚焦裁剪、RDP 聚焦裁剪、无焦点回落全量、SSH 聚焦但指令说“顺便连下 RDP”自动回落全量。

---

## 阶段四：WP-3 打穿 SSH（3 个子会话）

1. **WP-3.1 终端顺手交互**：在 [SshTerminal.tsx](file:///D:/claude/smart1.0/master/src/components/remote/SshTerminal.tsx) 接入 `@xterm/addon-search` + `@xterm/addon-web-links`；支持选中复制/右键粘贴、`Ctrl+Shift+C/V`、`Ctrl+Shift+F` 搜索浮条、`Ctrl+=/−/0` 字号缩放；保留浅色灰蓝终端配色并增强 ANSI 对比度可读性。
2. **WP-3.2 断线检测与一键重连**：SSH 推流通道结束时在终端顶栏浮出「连接已断开 · 重新连接」条（复用 `targetId` 建新会话并平滑接管标签，保留历史回滚）。
3. **WP-3.3 统一文件浏览组件**：抽 `master/src/components/file-explorer/RemoteFileExplorer.tsx` + `FileTransportAdapter`，先接通 SFTP（拖拽上传、路径直达、shadcn `Button`/`Table`/`Dialog` 统一浅色灰蓝视觉）。

---

## 阶段五：WP-4 打穿 C2 控制台（3 个子会话）

1. **WP-4.1 C2 终端命令补全与快捷交互**：[Terminal.tsx](file:///D:/claude/smart1.0/master/src/pages/Terminal.tsx) 增加按 Agent 类型（Demon/Archon/Specter/Phantom）提示的内置命令补全弹层 + `Ctrl+R` 历史模糊搜 + 单条回显折叠/复制/「发给 AI 分析」。
2. **WP-4.2 C2 文件管理迁移到统一文件浏览器**：复用 WP-3.3 的 `RemoteFileExplorer`，保留双栏与传输历史，清除页内裸 HTML 控件。
3. **WP-4.3 C2 屏幕页视觉与状态条对齐**：接入 WP-1.4 推流，顶部/底部工具栏与 RDP 状态条统一字号、图标与浅色灰蓝控件规范。

---

## 阶段六：WP-5 RDP 模块解耦 + 上帝文件拆瘦 + 回归锁死（4 个子会话）

1. **WP-5.1 拆瘦 `RdpCanvas.tsx`（774 行 → ≤ 180 行）**：拆出 `useRdpVideoChannel`、`useRdpInput`、`useRdpResize`、`useRdpPointer`、`useRdpPeripherals` 5 个隔离 hook；音频与剪贴板**默认开启**，单个通道报错时仅置自身降级状态并在状态条显示提示，绝不影响画面与键鼠。
2. **WP-5.2 拆分后端 `core/src/remote/rdp/session.rs`（1,084 行）**：拆成 `handshake.rs` / `loop_drive.rs` / `channels.rs`，纯结构拆分，不改线协议行为。
3. **WP-5.3 拆分后端 `core/src/ai/run.rs`（2,813 行）**：拆成 `prompt_assembly.rs` / `event_sink.rs` / `run_handle.rs` / `run.rs`（≤ 600 行），既有 53 个 AI 测试模块全绿。
4. **WP-5.4 RDP 六项回归门禁验收**：真机全量验证（首帧 <2s / 切焦不粘键 / 缩放无偏移 / 断线 3s 标失败可重连 / 音频剪贴板默认开且单路异常不拖垮主画面 / 同主机并发双击不互踢）。

---

## 每次提交的质量门禁

```powershell
cargo fmt --check
cargo clippy --tests
cargo check
cargo test -p smartlink-core --lib -- --test-threads=1
pnpm --dir master run build
```
