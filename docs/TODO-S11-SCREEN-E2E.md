# 待办：S11 屏幕流端到端联调（延迟 / 丢帧实测）

> 状态：**未开工，已登记为待办（2026-10-23）**
> 关联：`docs/SCREEN-STREAM-PROTOCOL.md` §S11、`docs/ROADMAP-v0.2.md`

---

## 1. 目标

起 teamserver + Windows agent（specter）+ master，用肉眼确认屏幕画面能从 agent 实时上屏，
并给出可复现的**端到端延迟**与**丢帧率**数字。

## 2. 先决条件：agent 侧推流还没写

S1–S10 只完成了「协议 + teamserver + master」。**agent 侧没有任何代码会把编码帧发出去**，
所以现在直接起服务是看不到画面的。证据：

| 事实 | 证据位置 |
|---|---|
| 2590 命令号已定义 | `common/src/demon/commands.rs:153`（`CommandScreenStream = 2590`） |
| teamserver 2590 入口已实现 | `teamserver/src/dispatch/screen_stream.rs`、`teamserver/src/screen_stream.rs` |
| master 订阅端点已实现 | `teamserver/src/websocket/screen.rs`、`master/src-tauri/src/screen_ws.rs` |
| **specter 的 `dispatch()` 没有 2590 分支**，落到 `_ =>` 返回 unhandled | `agent/specter/src/dispatch/mod.rs:472` |
| 全仓 `CommandScreenStream` 在 agent 侧零引用 | `Select-String` 扫描 `agent/specter` 无命中 |
| 采集/转换/编码（S4–S7）只有探针示例，没接主循环 | `agent/specter/src/screen/` 下无 stream/queue 文件 |

结论：S11 的「联调」本身依赖先补一块 agent 侧实现，不是单纯起进程。

## 3. 开工顺序（每项一个模块，单项 ≤300 行）

### 3.1 `agent/specter/src/screen/stream.rs`（新建，约 250 行）

- 采集 → 转换 → 编码 的**非阻塞单步**接口：
  `DxgiCapture::acquire()` → `Nv12Converter` → `ScreenEncoder::try_submit()` → `poll()`，
  每调用一次最多推进一帧，返回 `Option<EncodedPacket>`。
- 组帧复用 `common/src/demon/screen_stream.rs` 的 `ScreenFrame`（26 字节帧头 + 分片）。
- 复用 common 现成的 `ScreenFrameQueue`（容量 2，drop-oldest）与 `ScreenKeyframeThrottle`
  （丢帧后 250 ms 补关键帧、周期 5 s 兜底）。
- 首帧立即 `request_keyframe()`，避免打开页面要等一个 GOP。

### 3.2 命令入口（约 80 行）

- `CommandScreenStream` 载荷定义最小子命令：`[start u32 LE]` / `[stop u32 LE]`。
- **两条主循环都要接**：`agent/specter/src/agent/legacy_loop.rs` 与
  `agent/specter/src/agent/ecdh_loop.rs`；默认走 ECDH，只接 legacy 等于没接。
- specter 是 `#[tokio::main(flavor = "current_thread")]`（`agent/specter/src/main.rs:16`），
  **不能 `spawn` 阻塞任务**；推流必须做成主循环每轮 `poll_once()` 的有限步进。
- 帧出口复用现有 `send_callback_raw(command_id, request_id, payload)`
  （`agent/specter/src/agent/legacy_loop.rs:461`），command_id 固定 2590。

### 3.3 关键帧反向通道（阶段 1a 可先留空，但要在文档里标清楚）

- teamserver `request_keyframe` 目前是空操作（`teamserver/src/websocket/screen.rs:331`）。
- 若不补，弱网丢关键帧后最长要等 20 秒（GOP=600 @30fps）才恢复。

## 4. 联调步骤（实现完成后）

1. 起 teamserver：`target\debug\red-cell.exe --profile profiles\test.yaotl`
   （Host `127.0.0.1:40056`，listener `0.0.0.0:19100`，API key `changeme-api-key`）。
2. 构建并起 agent：`pwsh -File agent\specter\build-msvc-static.ps1`，
   用 profile 的 listener 上线；确认 sessions 列表出现 agent。
3. 起 master：`cd master; pnpm tauri dev`（`npm` 不在 PATH，必须 `pnpm`），
   连接 `http://127.0.0.1:40056`，API key 用 profile 里的值。
4. 发 2590 start，打开 Screen 页面，确认画面出现；再发 stop，确认码流停止。
5. 全程不注入记事本等宿主进程；测试结束关掉所有测试进程。

## 5. 验收指标（S11 要交的数字）

| 指标 | 采集方式 |
|---|---|
| 端到端延迟 | agent 与 master 时钟不同源，`capture_ts_us` 只能测「teamserver 收到 → 上屏」；完整延迟用屏幕上的毫秒计时器拍照比对 |
| 丢帧 | `ScreenStreamStats.received/published/dropped_no_subscriber/dropped_lagged/malformed`，每 5 s 一条 INFO（`teamserver/src/screen_stream.rs:105`） |
| 帧率 / 码率 | master 页面底栏 `stats.fps` / `stats.bitrateKbps` |
| 场景 | 静止桌面、拖动窗口、播放视频各 60 s，共 3 组 |

## 6. 顺带确认的环境事实

- `target\debug\red-cell.exe` 已存在；`target\release\red-cell.exe` 不存在。
- `agent\specter\target\...\specter.exe` 不存在，需先构建。
- `master\src-tauri\target\...\master.exe` 不存在，需 `pnpm tauri build` 或 `pnpm tauri dev`。
- 起服务前确认没有残留的 `red-cell` / `specter` / `master` 进程。
