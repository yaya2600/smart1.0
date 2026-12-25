# 实时屏幕流协议设计（阶段 1a）

> 状态：**S1–S11 已实现并完成端到端验收（帧头编解码 + 分片重组 + 发送队列/关键帧节流 + DXGI 主屏采集 + GPU 内 BGRA→NV12 + MF 硬件 H.264 编码 + MF 软件 MFT 兜底 + teamserver 独立帧通道 + `/api/v1/screen/{id}/frame` 拉取端点 + master 33 ms 拉帧循环与 WebCodecs 解码上屏 + agent 侧 2590 推流与失效退避 + WTS 会话状态看门狗）。2026-10-24 实测 1080×2284 / 29.87–30.75 fps / dropped=0，会话断开恢复后自动重建采集管线；详见 [TODO-S11-SCREEN-E2E.md](TODO-S11-SCREEN-E2E.md)**  **M1 新增：UDP 数据面已落地**（2590 载荷 UDP 端点扩展、UDP 数据报 / FEC / NACK / 保活、teamserver UDP 监听与端口公告，契约见 §10–§12；common 协议层与 teamserver 侧已完成，Specter 发端已合入，待 E2E 联调验证）。
> 关联：`docs/SCREEN-ENCODER-RESEARCH.md`（编码器与零拷贝实测）、`docs/ROADMAP-v0.2.md` 5.x
> 本文只定义「编码后的码流怎么从 agent 送到 master 并解码上屏」，不重复编码器选型。

---

## 0. 先纠正一条：GPU 零拷贝管线

用户此前质疑「DXGI 纹理读回内存再传回显存，多转了几次」是**对的**，之前的表述有误。
正确管线（与 `SCREEN-ENCODER-RESEARCH.md` §1.1 一致，已实测 104.7 fps）：

```text
DXGI Desktop Duplication
  -> ID3D11Texture2D（BGRA，留在显存）
  -> ID3D11VideoProcessor::VideoProcessorBlt（GPU 内 BGRA -> NV12，约 2.8 ms/帧）
  -> NV12 ID3D11Texture2D（仍在显存）
  -> MFCreateDXGISurfaceBuffer + IMFSample（只包一层描述，不搬像素）
  -> MF 硬件 H.264 编码器（直接读显存）
  -> H.264 Annex-B 码流（**唯一一次回读 CPU，且是压缩后的几十 KB**）
```

整条链路 CPU 只处理压缩后的码流。只有**软件 MFT 兜底路径**（机器没有硬件编码器时）
才不得不把 NV12 读回内存，因为软件 MFT 不认 DXGI surface；那是性能兜底路径，不是主路径。

---

## 1. 传输路径

```text
specter (Windows agent)
   H.264 码流 -> 现有 Demon HTTP 回调（每帧一个 POST）
        |
        v
teamserver（red-cell，独立进程，不改协议）
   2590 handler -> 独立帧通道（ring buffer，容量 2）
        |
        v
master（Tauri WebView2）
   33 ms 轮询 GET /api/v1/screen/{id}/frame，取最新一帧
```

**明确不做的两件事：**

1. **不新开 agent 侧 WebSocket。** 继续复用 Demon HTTP 回调，原因：现成加密、
   现成重连、现成 DoH 兜底、agent 侧无需新增出站端口（用户已确认）。
2. **屏幕帧不走 EventBus。** 原因见 §1.1。

### 1.1 为什么屏幕帧必须绕开 EventBus

| 问题 | 现状 | 后果 |
|---|---|---|
| 容量 | `teamserver/src/events.rs:13` `DEFAULT_EVENT_BUS_CAPACITY = 256`，底层 `tokio::sync::broadcast` | 视频帧塞满后**静默丢弃**，且丢的是任意事件，不是最旧帧 |
| 编码开销 | `AgentResponse` 事件把二进制 base64 进 JSON（`dispatch/response.rs:440/460/481`） | 体积 +33%，每帧 80 KiB 变成约 107 KiB，还要 JSON 解析 |
| 语义 | EventBus 是「事件广播」 | 视频需要「只保留最新、满了丢最旧」的背压语义，EventBus 不提供 |

结论：屏幕帧走**独立通道**——teamserver 内每 agent 一个「最新帧」快照槽 + 三个 REST 拉取端点。

---

## 2. 命令号

新增 `DemonCommand::CommandScreenStream = 2590`（定义在 `common/src/demon/commands.rs`）。

- 现有 25xx 段占用：2510 截图、2520 pivot、2530 transfer、2540 socket、2550 kerberos、
  2560 memfile、2570 package dropped、2580 harvest。2590 空闲。
- **不能复用 2510 截图命令**：现有 `teamserver/src/dispatch/screenshot.rs` 会把整张图
  写进 SQLite loot 表并广播 `LootNew`，流式场景每帧写库会拖垮 teamserver。
- 2590 必须有自己的 handler，与 2510 完全隔离。

---

## 3. 单帧负载格式

一个 HTTP POST 承载一帧（一个 `DemonCallbackPackage`，command_id = 2590）。

注意层级：**Demon 回调外层是大端**（`command_id u32 BE` + `request_id u32 BE` +
`length u32 BE` + payload），**payload 内部字段用小端**（与现有 screenshot payload
`[success u32 LE][image_len u32 LE]` 保持一致的风格）。

帧头 26 字节，小端：

| 偏移 | 长度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 4 | `magic` | 固定 `0x53434D31`，即 ASCII `SCM1`（Screen Capture Message v1）。防止把别的回调误当帧解析 |
| 4 | 4 | `frame_seq` | 帧序号，从 0 单调递增。接收端据此判断丢帧 |
| 8 | 8 | `capture_ts_us` | 采集时刻，微秒。QPC 相对基准（进程启动时取一次），**不是墙钟**，只用于算端到端延迟 |
| 16 | 1 | `flags` | bit0 = 关键帧（IDR，首段带 SPS/PPS）。其余位保留，必须为 0 |
| 17 | 1 | `reserved` | 必须为 0。预留给后续（如 ROI 标记） |
| 18 | 2 | `fragment_index` | 分片下标，0 起 |
| 20 | 2 | `fragment_total` | 本帧总分片数，>= 1 |
| 22 | 4 | `payload_len` | 本片负载字节数 |
| 26 | N | `payload` | H.264 Annex-B 码流片段 |

头部固定 26 字节，相对 1080p 关键帧（实测 < 400 KB）占比 < 0.01%。

### 3.1 为什么现在就带分片字段

阶段 1a 恒为 `fragment_index = 0, fragment_total = 1`：axum 默认请求体上限 2 MB，
1080p 关键帧远低于此，不需要分片。

字段仍保留，是为了阶段 2 的 UDP 通道直接复用同一帧头，不必升级到 `SCM2`。
代价只有 4 字节/帧。

### 3.2 版本升级规则

`magic` 末位字符即版本号。不兼容变更 -> `SCM2`。接收端遇到未知 magic 必须
**整包丢弃并计数**，不得猜测解析。

---

## 4. 背压模型

两端都采用「容量 2 + drop-oldest + 计数」：

```text
agent:    编码线程 -> [队列 2] -> 发送线程      满则丢最旧帧
teamserver: 2590 handler -> [队列 2] -> WS 推送  满则丢最旧帧
```

- 容量选 2 而不是 1：允许「正在发的一帧 + 排队一帧」，避免轻微抖动就丢帧。
- 选 2 而不是更大：实时屏幕宁可丢帧也不攒延迟。攒 10 帧 = 333 ms 延迟。
- `dropped_frames` 计数两端都要有，INFO 日志每 5 秒汇总一次
  （`screen stream agent=<id> sent=<n> dropped=<n> fps=<f>`）。
- 队列实现在 `common/src/demon/screen_queue.rs`（`ScreenFrameQueue`），
  节流器在 `common/src/demon/screen_keyframe.rs`（`ScreenKeyframeThrottle`），
  agent 与 teamserver 共用。队列**只负责丢帧与计数，不读时钟、不产生请求**：
  `push` 返回 `DroppedOldest`（`dropped_frame() == true`）时，调用方必须
  立即用当前单调时间走 `FrameLoss` 请求；`discard`（无订阅者）不补帧。
  `stats()` 提供累计计数。
- **丢帧必须补，但不是每丢一帧补一个。** H.264 的 P 帧只记录与参考帧的差，
  中间断一帧，后面的 P 帧全部参考错误：不补 IDR 就会一直花屏到下一次兜底。
  代价是 IDR 通常是 P 帧的 5~15 倍（150~400 KB vs 8~35 KB；默认 20 Mbps 下
  实测平均 83 KB/帧，见 `SCREEN-ENCODER-RESEARCH.md` §2.5.2）。
- 因此策略是「丢帧尽快补 + 周期兜底」两条独立路径，统一走
  `ScreenKeyframeThrottle`，同一时刻最多一个在途请求：
  - `FrameLoss`：`push` 返回 `DroppedOldest` 时立即请求，间隔 250 ms，
    把一次网络抖动里的连续丢帧合并成一次 IDR；
  - `PeriodicFallback`：兜底 5 秒。覆盖「没丢帧但解不出来」（首帧丢失、
    解码器被重置、参考链在编码器侧重置）；
  - `force()`：新订阅者加入、暂停恢复，无视间隔立即出图；
  - 接收端发现 `frame_seq` 跳号时，也可通过 WS 发 `request_keyframe`。
- 兜底间隔的带宽账（1080p30 / 5 Mbps，IDR 约 300 KB）：

  | 兜底间隔 | IDR 平均占用 | 占码率 | 参考 |
  |---|---|---|---|
  | 1 秒 | 约 2.4 Mbps | 约 48% | 太贵 |
  | 2 秒 | 约 1.2 Mbps | 约 24% | ryl 的取值 |
  | **5 秒（本实现默认）** | **约 0.48 Mbps** | **约 10%** | 推荐 |

  rustdesk 不设周期 GOP，完全靠「队列挤掉帧就发 `RefreshVideo`」按需请求
  （`ref-rustdesk/src/client/io_loop.rs:1556`）；ryl 用 2 秒周期
  （`ryl/plugins/remote-screen/master/BroadcastSourceHub.cpp:25`）。
  本实现取两者之长：按需补帧保证恢复速度，5 秒兜底防止无声花屏。
- 关键帧丢失后接收端必须等下一个关键帧（`flags & 1`），不能拿 P 帧硬解。

---

## 5. teamserver 端点

```text
GET  /api/v1/screen/{id}/meta       → 流参数 + 快照槽统计（JSON）
GET  /api/v1/screen/{id}/frame      → 最新帧二进制 `[1 字节 flags][Annex-B]`；尚无帧返回 204
POST /api/v1/screen/{id}/keyframe   → 请求编码器尽快产出一个关键帧
```

`id` 为 agent id 的十六进制串（可带 `0x` 前缀），与其余 `/api/v1` 接口口径一致。

**鉴权走 `x-api-key`。** 三个端点挂在 `/api/v1` 下，和 agent / loot 接口共用同一套
中间件。master 是 Tauri 进程，由 Rust 侧持有 profile 里的 API key，浏览器永远看不到
凭证。原先 WS 端点需要「首帧 JSON 认证」是因为 WebView2 的 `new WebSocket()` 加不了
自定义头——改拉取后这个限制随 WS 一起消失。

**拉取模型。** teamserver 侧只有一个快照槽（`teamserver/src/frame_sink.rs`），
每个 agent 保留最新一帧完整画面。master 每 33 ms 拉一次；没有新帧时重复拿到同一份
`Arc` 快照，代价只是一次本机 HTTP 往返。消费端慢或暂停只会看到旧帧，不会积压延迟。
没有订阅、没有连接状态、没有断开清理。

响应头（诊断用，前端不依赖）：

| 头 | 含义 |
|---|---|
| `content-type` | 固定 `application/octet-stream` |
| `x-screen-frame-seq` | 帧序号（十进制），抓包时对齐「哪帧丢了」 |
| `x-screen-capture-ts-us` | 采集时刻（QPC 微秒，非墙钟） |

- 帧体**不做 base64**，直接二进制；每帧只多 1 字节 flags。
- flags 的 bit0=1 表示关键帧，其余位保留为 0。
- `keyframe` 请求体可省略；`{"reason":"render-freeze"}` 这类字段只写日志。
- 帧不写 SQLite、不发 `LootNew`、不进审计日志。

---

## 6. master 侧解码

WebView2 自带 H.264 硬解码。优先级：

1. **WebCodecs `VideoDecoder`**：直接喂 Annex-B 访问单元，延迟最低，无需封装容器。
2. **MSE + fMP4**：WebCodecs 不可用时兜底，需要把 Annex-B 包成 fMP4 分片。
3. 两者都不可用 -> 页面提示「当前环境不支持 H.264 解码」，并回落到截图模式（阶段 2 再议）。

阶段 1a 只实现第 1 条，第 2 条留接口。

---

## 7. 测试用例设计（已确认；T1~T3 已实现）

### T1 命令号与常量

| 编号 | 用例 | 断言 |
|---|---|---|
| T1.1 | `CommandScreenStream` 数值 | `u32::from(...) == 2590` |
| T1.2 | 与现有命令无冲突 | 遍历 `DemonCommand` 全部值，2590 只出现一次 |
| T1.3 | 字符串常量 | `COMMAND_SCREEN_STREAM_ID == "2590"` |

### T2 帧头编解码

| 编号 | 用例 | 断言 |
|---|---|---|
| T2.1 | 典型帧往返 | 编码后再解码，8 个字段逐一相等，payload 字节完全一致 |
| T2.2 | 空负载 | `payload_len = 0` 往返成功 |
| T2.3 | 末片下标 | `fragment_index = fragment_total - 1` 往返成功 |
| T2.4 | 缓冲区不足 26 字节 | 返回 `Err`，不 panic、不越界 |
| T2.5 | 声明的 `payload_len` 大于实际剩余 | 返回 `Err`（不得截断后当成功） |
| T2.6 | header 之后有多余字节 | 返回 `Err`（严格模式，防解析错位） |
| T2.7 | `fragment_total = 0` | 返回 `Err` |
| T2.8 | `fragment_index >= fragment_total` | 返回 `Err` |
| T2.9 | magic 错误 | 返回 `Err`，错误信息含期望值 |
| T2.10 | `reserved != 0` | 返回 `Err`（避免以后版本字段被误用） |
| T2.11 | `flags` 保留位非 0 | 解码成功但保留位被清零（前向兼容）；记录 debug 日志 |

### T3 组帧器（仅当 `fragment_total > 1` 时启用）

| 编号 | 用例 | 断言 |
|---|---|---|
| T3.1 | 单分片帧 | 立即产出完整帧，不进入缓冲 |
| T3.2 | 两片按序到达 | 重组结果与原始数据逐字节相等 |
| T3.3 | 两片乱序到达（1 后 0） | 重组结果正确 |
| T3.4 | 重复分片 | 不重复追加，结果仍正确，`duplicate_fragments` 计数 +1 |
| T3.5 | 缺片超时（默认 500 ms） | 丢弃整帧，`dropped_frames` 计数 +1 |
| T3.6 | 新 `frame_seq` 到来而旧帧未完成 | 丢弃旧帧，`dropped_frames` 计数 +1，开始新帧 |
| T3.7 | 同一 `frame_seq` 但 `fragment_total` 变化 | 丢弃并报错，不得混组 |

### T4 快照槽与拉取端点（T4.1–T4.5 已实现）

| 编号 | 用例 | 断言 |
|---|---|---|
| T4.1 | 2590 回调路由 | 进入帧通道，**不写 SQLite loot 表**，不广播 `LootNew`/`AgentResponse` |
| T4.2 | 新帧覆盖 | 快照槽只保留最新一帧，`stored_frames` 递增，拉到的永远是最近一帧 |
| T4.3 | 无人拉取 | 帧照常写入快照槽，不做广播与唤醒；拉取端来取即拿最新帧 |
| T4.4 | 鉴权 | 缺 `x-api-key` 或 key 错误返回 401，与其他 `/api/v1` 接口一致 |
| T4.5 | 无连接状态 | 拉取是无状态请求，没有订阅表与断开清理；`forget_agent` 只清快照槽 |

### T5 回归

| 编号 | 用例 | 断言 |
|---|---|---|
| T5.1 | 2510 截图 | 行为完全不变（仍写 loot 表 + 广播 `LootNew`） |
| T5.2 | 其他 25xx 命令 | 分发结果不受影响 |

---

## 8. 实施拆分（每项 ≤ 300 行，一次会话只做一项）

| 序号 | 内容 | 预计改动 | 依赖 |
|---|---|---|---|
| S1 | `CommandScreenStream = 2590` + 帧头编解码（`common/src/demon/screen_stream.rs`）+ T1、T2 | 约 220 行（含注释与测试） | 无 |
| S2 | 组帧器 + T3 | 约 180 行 | S1 |
| S3 | agent 侧发送队列（容量 2 + drop-oldest）+ 计数 | 约 150 行 | S1 |
| S4 | DXGI 采集（Desktop Duplication，主屏）— **已实现**：`agent/specter/src/screen/dxgi_capture.rs`，真实桌面 3440x1440 取帧验证通过 | 约 420 行（含注释） | 无（可与 S1 并行） |
| S5 | GPU 内 BGRA -> NV12（VideoProcessorBlt）— **已实现**：`agent/specter/src/screen/nv12_converter.rs` | 约 350 行（含注释） | S4 |
| S6 | MF 硬件 H.264 编码器（异步 MFT + `ICodecAPI` 低延迟）— **已实现**：`agent/specter/src/screen/mf_encoder.rs`；3440x1440 / AMDh264Encoder / Annex-B，首段含 SPS+PPS+IDR；**2026-11-11 复测修正**：合成画面 QVS=0/10 约 25.7 fps、QVS=100 约 14.7 fps（旧记录 30.0 fps 来自非代表性桌面画面） | 约 1150 行（含注释与测试） | S5 |
| S7 | 软件 MFT 兜底 — **已实现**：`agent/specter/src/screen/mf_software_encoder.rs`（同步 MFT + NV12 CPU 回读）+ `encoder.rs`（`ScreenEncoder` 自动降级）；本机 3440x1440 实测回读 5.48 ms/帧，首段 SPS+PPS+IDR 齐全，ffmpeg 解码画质正常 | 约 900 行（含注释与测试） | S6 |
| S8 | teamserver 2590 handler + 帧通道 + T4 — **已实现**：`teamserver/src/screen_stream.rs`（容量 2 广播环 + 无订阅者丢弃计数）+ `teamserver/src/dispatch/screen_stream.rs`（只进通道，不写库不发事件） | 约 380 行（含注释与测试） | S1 |
| S9 | 拉取端点 — **已实现（P4）**：`teamserver/src/api/screen.rs`（meta / frame / keyframe；二进制帧带 1 字节 flags 前缀；鉴权复用 `/api/v1` 的 `x-api-key` 中间件）+ `teamserver/src/frame_sink.rs`（每 agent 最新帧快照槽） | 约 330 行（含注释与测试） | S8 |
| S10 | master 侧拉帧 + WebCodecs 解码 + 渲染 — **已实现（P4）**：`master/src-tauri/src/screen.rs`（`screen_frame` 命令，Rust 侧注入 api_key 直连 teamserver）+ `master/src/lib/screenDecoder.ts`（SPS 解析 codec 字符串 + VideoDecoder）+ `master/src/lib/useScreenStream.ts`（33 ms 串行拉帧）+ `master/src/pages/Screen.tsx`（canvas 上屏与指标） | 约 700 行（含注释与测试） | S9 |
| S11 | 端到端联调 + 延迟/丢帧实测报告 — **已完成（2026-10-24）**：`agent/specter/src/agent/screen_bridge.rs`（2590 start/stop 与推流节拍）+ `agent/specter/src/screen/stream.rs`（采集→编码单步管道、`ACCESS_LOST` 退避、会话恢复自动重建）+ `stream_session.rs`（WTS 会话看门狗）+ `stream_idle.rs`（静帧复用）+ `stream_rebuild.rs`（2/4/8/16/30 秒退避）。609 单测通过；实测 1080×2284 / 29.87–30.75 fps / `dropped=0` / `in_flight=0`，会话 `Disc → Active` 后自动恢复出帧，详见 [TODO-S11-SCREEN-E2E.md](TODO-S11-SCREEN-E2E.md) | 约 400 行（新增）+ 实测 | S1-S10 |

### S6 实测结论（2026-10-23，本机 RX 580 + 3440x1440）

- 编码器：`AMDh264Encoder`，H.264 High Profile（100），Annex-B 输出；首段 NAL 顺序为
  AUD(`09`) → SPS(`67`) → PPS(`64`) → IDR，`sequence_header` 为 0 字节（参数集内联在首段）。
- 帧率：旧探针连续跑 5 秒，送帧 150 / 出流 150 段，曾报 **30.0 fps**，平均送帧间隔 33.3 ms；
  另一轮 146 段 / 5 秒 = 29.2 fps。首段 124,328 字节。该数字**不能当作 3440x1440 的编码上限**：
  旧探针读真实桌面，画面运动量低，且送帧节奏受抓屏反馈牵引，采样不具代表性；以 2026-11-11
  合成画面复测为准（见下节）。
- 5 秒分段耗时：抓屏 3.5 ms、颜色转换 7.1 ms、`ProcessInput` 23.7 ms、收码流 141.4 ms。
  瓶颈不在抓屏，送帧必须等编码器要输入。

### S6 复测修正（2026-11-11，本机 RX 580 + 3440x1440，合成滚动画面）

探针：`mf_encoder_probe --synthetic`，每次 3 秒采样，`AMDh264Encoder`，High Profile（100）。
`QualityVsSpeed` 呈台阶式（0 与 10 同档、30 与 50 同档），方向是 **0 = 最快、100 = 最慢（画质）**：

| 分辨率 | QualityVsSpeed | 实测 fps | 约合码率 | 每帧字节 |
|---|---:|---:|---:|---:|
| 3440x1440 | 0 / 10 | 25.7 | 139.3 Mbps | 678 KB |
| 3440x1440 | 30 / 50 | 23.3 | 124.2 Mbps | 665 KB |
| 3440x1440 | 100 | 14.7 | 80.2 Mbps | 684 KB |
| 1920x1080 | 0 / 10 | 56.3 | 132.4 Mbps | 294 KB |
| 1920x1080 | 100 | 32.3 | 74.7 Mbps | 289 KB |
| 640x360 | 0 | 249 | 约 75 Mbps | — |

结论：

- **编码器不按 `MF_MT_FRAME_RATE` 节流**：640x360 合成输入实测 249 fps，送帧间隔完全由
  编码器背压决定。生产链路的 30 fps 来自 `agent/specter/src/agent/screen_bridge.rs`：
  目标帧率 30 fps（`SPECTER_STREAM_TARGET_FPS`），节拍由采集阻塞 + `spf - elapsed`
  补差实现；`SPECTER_STREAM_SLICE_MS` 只是单次采集等待上限的 A/B 开关。3440x1440
  编码器最多约 25.7 fps，节拍快于吞吐时只能丢帧。
- **除 `QualityVsSpeed` 外码控全部无效**：`AVEncCommonRateControlMode`（CBR）、
  `AVEncCommonMeanBitRate` / `MaxBitRate` / `BufferSize` / `MeanBitRateInterval`、
  `AVEncVideoEncodeQP` / `MinQP` / `MaxQP` 写入均返回成功并回读一致，但码流大小不变。
  该驱动只认 `QualityVsSpeed` 与分辨率，`DEFAULT_BITRATE_BPS` 只是提示值。
- **6.4 fps 是端到端指标，不是编码器吞吐**：`master/src/lib/useScreenStream.ts` 的
  `publishStats` 统计的是「拼帧完成并送达 master」的帧（含随后被门控丢弃的帧，见 `master/src/lib/useScreenStream.ts:219-240`）；真正上屏的帧还要再减去 `droppedFrames`。3440x1440 原始码流约 139 Mbps，
  叠加 UDP FEC（P 帧 RS(11,2/3) 放大 18%/27%，I 帧 RS(104,21/31) 放大 20%/30%）后极易打爆链路，引发 NACK 与关键帧风暴，
  把端到端帧率压到 6.4。排查时先看 master 的 `bitrateKbps` / `droppedFrames` /
  `frozenEpisodes`，再看 agent 的 `frames_sent` / `frames_dropped` / `nacks_sent` /
  `idr_requests_received`。
- 要真正压码率，需改用 AMF 或 D3D12 Video Encode（当前未立项）；短期手段是超宽屏默认
  降到 1080p（约 56.3 fps / 132 Mbps），或接受 3440x1440 约 25 fps 并提高链路预算。

### S6 四条硬约束（违反会直接掉到 10 fps 或整条流水线报错）

1. **`GetEvent` 必须传 `MF_EVENT_FLAG_NO_WAIT`。** flags=0 是阻塞等待，轮询形态会卡死；
   非阻塞返回 `MF_E_NO_EVENTS_AVAILABLE` 是正常状态，不是错误。
2. **一个 `METransformHaveOutput` 事件只能调用一次 `ProcessOutput`。** AMDh264Encoder 第二次
   调用直接返回 `0x8000FFFF`（灾难性故障）。FFmpeg `mf_receive_sample` 与 Spike H 同样是
   「一个事件取一个样本」，不要写循环排空。
3. **送帧必须完全事件驱动。** 只有 `needs_input()` 为真时才抓屏、转换、`ProcessInput`；
   如果在每轮末尾再加固定 `sleep(33ms)`，编码延迟会串行叠加到每帧，实测掉到约 10 fps。
4. **应用层不要再叠加 30 fps 节流。** 编码器不按 `MF_MT_FRAME_RATE` 自节流（640x360
   实测 249 fps），送帧节奏完全由背压决定。应用层用固定 `Sleep` 补齐只会把定时器误差
   叠加进每一帧（旧实测约 28 fps），还会把编码器背压误判成帧率不足。生产链路的 30 fps
   由 `screen_bridge` 的 `SPECTER_STREAM_TARGET_FPS`（默认 30）控制：采集阻塞当节拍源，
   只补 `spf - elapsed` 的差额，不再叠加固定 33 ms 睡眠；编码器吞吐不足时由该层丢帧。

补充边界：桌面完全静止时 DXGI Desktop Duplication 不产生新帧（`NoChange`），编码器会复用
上一张 NV12 纹理继续编码；但在拿到**首帧之前**无法出流，产品层需要提示「等待桌面刷新」。
另外禁止发送 `MFT_MESSAGE_COMMAND_FLUSH`：预热阶段发送会让部分驱动持续返回 `0x8000FFFF`。

### S7 实测结论（2026-10-23，本机 RX 580 + 3440x1440，`--software` 强制软件路径）

- 编码器：`H264 Encoder MFT`（Windows 自带同步软件编码器），H.264 Main Profile（77）；
  输出类型自带 39 字节 `sequence_header`（SPS+PPS），首段仍按 Annex-B 内联参数集。
- 5 秒运动画面（橙色窗口移动 + 时间戳）：抓屏 296 帧、接收送帧 624 次、出流 611 段
  （关键帧 21 段）、共 3,270,026 字节、访问丢失 0 次。接收速率约 125 帧/秒，
  是「重复送同一张纹理」时的吞吐上限，说明 30 fps 有充足余量；生产路径只送 DXGI 新帧。
- GPU→CPU 回读：累计 3,418.5 ms / 624 次 = **5.48 ms/帧**（3440x1440 NV12 约 7.4 MiB）；
  含回读与编码的 `ProcessInput` 合计 4,611.3 ms，平均 7.39 ms/帧。
- 首段 83,255 字节，Annex-B 起始码为真，SPS(`7`)/PPS(`8`)/IDR(`5`) 齐全；
  码流用 ffmpeg 7.1 解出单帧 PNG，颜色、几何、行对齐均正常（证明按 `RowPitch` 逐行
  拷 Y/UV 平面是对的，没有出现花屏或偏色）。
- 自动选择：本机 `ScreenEncoder::new()` 选中的是硬件 `AMDh264Encoder`；
  软件路径只在硬件不可用或类型协商失败时启用。两条路径共用同一套
  `MfEncoderConfig`、`EncodedPacket` 与 SPS/PPS 补齐逻辑。

软件路径的三条实现约束：

1. **同步 MFT 没有 `IMFMediaEventGenerator`。** 不能等事件、不能 `cast`；送完帧直接循环
   `ProcessOutput`，直到 `MF_E_TRANSFORM_NEED_MORE_INPUT`。
2. **软件 MFT 不认 D3D11 纹理。** 必须先 `CopyResource` 到 STAGING 纹理再 `Map` 回读；
   回读是 CPU 成本的主要来源（本机 5.48 ms/帧），也是软件兜底与硬件零拷贝的本质差别。
3. **`MF_E_NOTACCEPTING` 是正常的背压。** 输出没取走时编码器拒收，`try_submit` 返回
   `Ok(false)`，调用方保留该帧重试；此时不能丢弃关键帧请求。

---

## 9. 尚未验证（实现前必须承认的空白）

1. ~~真实 DXGI Desktop Duplication 采集~~ — **已验证（2026-10-23）**：`dxgi_probe` 示例在 3440x1440 桌面上取样 5.01s，画面变化期间抓到 53 帧（10.6 fps，与测试窗口 120ms 换色节奏一致），`AccumulatedFrames` 最大 1（无累积丢帧）；桌面静止时按设计返回 `NoChange`。
   **S5 同机验证**：`nv12_probe` 采样 5.00s 转换 52 帧，`VideoProcessorBlt` CPU 提交 0.479 ms/帧（GPU 异步执行）；回读 NV12 得 Y min=0 / max=255 / mean=27.7、U mean=127.3、V mean=131.5，色度接近中性，确认输出是真实画面而非全零。
2. ~~`ICodecAPI` 的码率与 `AVLowLatencyMode` 在真抓屏 + 真实运动画面下的效果~~ — **已验证，2026-11-11 复测修正**：`AVLowLatencyMode`、`AVScenarioInfo=DisplayRemoting`、GOP=600 均生效，Annex-B 首段 SPS/PPS/IDR 齐全；但除 `QualityVsSpeed` 外，CBR / MeanBitRate / MaxBitRate / BufferSize / MeanBitRateInterval / QP 写入均被驱动忽略（回读一致、码流不变）。3440x1440 编码上限为 QVS=0/10 约 25.7 fps、QVS=100 约 14.7 fps；旧记录「稳定 30.0 fps」来自非代表性桌面画面，已更正。曲线见第 8 节「S6 复测修正」。
3. ~~无硬件编码器机器的软件 MFT 兜底实测~~ — **已验证（2026-10-23）**：`mf_encoder_probe --software` 在本机强制走软件路径，3440x1440 回读 5.48 ms/帧、出流含完整 SPS/PPS/IDR、ffmpeg 解码画面正常。注意本机本身有硬件编码器，验证的是「软件 MFT 代码路径」，不是「物理上没有硬件编码器的机器」；后者只剩驱动枚举差异，已加不带 `TRANSCODE_ONLY` 的二次枚举兜底。
4. 公网高 RTT 下的吞吐与首帧时间。
5. axum 默认 2 MB body limit 在更高分辨率/更高码率关键帧下是否够。3440x1440 @ 8 Mbps 首段实测 124 KB，当前无风险；后续若上调码率或改 4K 高刷需复核。

### S9/S10 拉取改造结论（P4）

**端点。** 原 `/ws/screen/{agent_id}` 已被三个 REST 端点取代（`teamserver/src/api/screen.rs`）：
`GET /api/v1/screen/{id}/meta`、`GET /api/v1/screen/{id}/frame`、
`POST /api/v1/screen/{id}/keyframe`。鉴权改用 `/api/v1` 共用的 `x-api-key` 中间件，
master 由 Rust 侧持钥，浏览器不接触凭证。

**帧格式没变。** 仍是 `[1 字节 flags][Annex-B]`；前端直接用 `flags & 1` 构造 WebCodecs
的 `EncodedVideoChunk.type`（`key` / `delta`），解码逻辑零改动。

**为什么砍掉 WS 和本机回环代理。** 原来是：浏览器 WS 加不了自定义头、也关不掉证书
校验（teamserver 自签），所以 master 在 `127.0.0.1:0` 开一次性 WS 端口做 TLS 与认证
中转。单机单用户后这套「回环代理 + 首帧认证 + 订阅表 + 断开清理」全是纯开销：
master 的 Rust 侧本来就能直接发带 `x-api-key` 的请求。改拉取后 master 少一个 WS
端口和 `tokio-tungstenite` 依赖，teamserver 少一张订阅表、广播唤醒和 4401/4402
关闭码分支。

**背压语义。** 快照槽只保留最新一帧：消费端慢只会看到旧帧，不会积压延迟；没人看时
也没有广播与唤醒，空闲开销为零。代价是同一帧可能被重复拉取，33 ms 间隔下就是一次
本机回环 HTTP，实测可忽略。

**渲染。** 每帧 `drawImage` 到 canvas 后必须 `frame.close()`，否则几秒内就会把解码
队列和显存撑爆。canvas 只在分辨率变化时改 `width/height`，避免每帧重排闪烁。

**codec 字符串仍从 SPS 解析。** 硬件路径是 High（`avc1.64xxxx`）、软件 MFT 是 Main
（`avc1.4dxxxx`），写死任何一个都会让另一条路径的 `configure` 抛
`NotSupportedError`。

**关键帧请求已接通。** `POST /keyframe` 只往 `FrameSink` 登记标志，真正的协议动作在
UDP 循环里做（`teamserver/src/screen_udp.rs` `consume_operator_idr_request`）：
只有那里持有可变通道句柄，才能重置状态并发 `send_idr_request`。登记时 agent 可能还
没有 UDP 通道，请求会留在槽里等通道建立（最长一个 TTL），`forget_agent` 或 TTL
到期会清除。

---

## 10. 2590 载荷扩展格式（权威契约）

M1 起，`CommandScreenStream = 2590` 的 payload 首字节仍是 action，后续可选携带
agent 应推流到的 UDP 端点。本节是 master → teamserver → agent 的**唯一权威契约**；
Specter / Phantom 的解析实现与 master 的组包逻辑都必须以此为准。

| 偏移 | 长度 | 字段 | 含义 |
|---|---|---|---|
| 0 | 1 | `action` | `1` = start（开始推流），`0` = stop（停止推流） |
| 1 | 2 | `udp_port` | 仅当 `len >= 3` 存在；u16 **大端**；合法范围 `1..=65535` |
| 3 | 1 | `host_len` | 仅当 `len >= 4` 存在；`host` 的 UTF-8 **字节数**，上限 255 |
| 4 | `host_len` | `host` | UTF-8 主机名（IP 或域名），不含端口 |

解析规则按 payload 长度分档：

| 条件 | 行为 |
|---|---|
| `len == 1` | 旧行为：agent 回退到自身回连地址（回调对端 IP）+ 端口 `2601` |
| `len >= 3` | 读取 `bytes[1..3]` 作为 `udp_port`（u16 大端） |
| `len >= 4` | 读取 `bytes[3]` 作为 `host_len`，再读 `bytes[4..4+host_len]` 作为 `host` |
| `len == 2` | 端点字段不完整，回退旧行为（回连地址 + 2601） |
| `4 + host_len > len` | host 字段被截断，host 不可用；端口仍合法时只使用端口 |
| `udp_port` 不在 `1..=65535`（含 0） | 整个端点视为非法，回退旧行为 |
| `host_len > 255` | 线格式不可能出现（`host_len` 只有 1 字节）；master 组包侧超长时丢弃 host、仅保留端口 |
| `host_len == 0` | 等价于「未指定主机」，agent 使用回连地址，端口仍可生效 |

约束：

- `host_len` 是 **UTF-8 字节数**，不是字符数；中文域名或非 ASCII 主机名按字节计。
- stop（`action = 0`）忽略后续端点字段，只执行停止动作。
- master 在 `normalizeScreenUdpEndpoint()` 层把非法端点收敛成 `undefined`，最终发单字节 `0x01`（旧行为），保证新旧组件互通；`buildScreenStreamPayload()` 只在调用方绕过该层、直接传入非法端口时抛 `RangeError`，属编程错误而非运行时输入。
- 旧 agent 只读 `payload[0]`，因此新 master 携带扩展字段对旧 agent 安全（多余字节被忽略）。
- 多余尾部字节一律忽略，为后续扩展留余地。

实现位置：

- master 组包：`master/src/lib/screenStreamCommand.ts` — `buildScreenStreamPayload()`、`normalizeScreenUdpEndpoint()`；常量 `SCREEN_UDP_PORT_MIN = 1`、`SCREEN_UDP_PORT_MAX = 65535`（两者导出）、`SCREEN_UDP_HOST_MAX_BYTES = 255`（文件内常量，未导出）。
- Specter 解析：`agent/specter/src/agent/screen_bridge.rs` — `SCREEN_ACTION_START = 1`、`SCREEN_ACTION_STOP = 0`、`parse_screen_action()`；已支持 2590 载荷里的扩展端点字段（host + port），发端实现见 `agent/specter/src/agent/screen_udp.rs`。

---

## 11. UDP 数据报结构速查

本节所有数字均从 `common/src/screen/` 下的常量核对得出，不凭记忆填写；
改动这些常量时必须同步改本节。

### 11.1 两个头别混：SCM1 是 HTTP 帧头，UDP 头是 18 字节

| 头 | 长度 | 所在层 | 字节序 | 定义位置 |
|---|---|---|---|---|
| SCM1 单帧头 | 26 字节 | HTTP 回调 payload 内部 | 小端 | `common/src/demon/screen_stream.rs` |
| UDP 数据报头 | 18 字节 | UDP 数据报最前 | 大端 | `common/src/screen/udp_header.rs` |

**SCM1 单帧头（26 字节，小端）**与 §3 一致：

| 偏移 | 长度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 4 | `magic` | `SCM1`（`0x53434D31`） |
| 4 | 4 | `frame_seq` | 帧序号，从 0 单调递增 |
| 8 | 8 | `capture_ts_us` | 采集时刻（微秒，QPC 相对基准） |
| 16 | 1 | `flags` | bit0 = IDR 关键帧 |
| 17 | 1 | `reserved` | 必须为 0 |
| 18 | 2 | `fragment_index` | 分片下标，0 起 |
| 20 | 2 | `fragment_total` | 本帧总分片数，≥ 1 |
| 22 | 4 | `payload_len` | 本片负载字节数 |
| 26 | N | `payload` | H.264 Annex-B 码流片段 |

### 11.2 UDP 数据报头（18 字节，大端）

| 偏移 | 长度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 1 | `type` | `0`=data、`1`=nack、`2`=idr_req、`3`=keepalive |
| 1 | 1 | `flags` | bit0=IDR（`0x01`）、bit1=last_frag（`0x02`）、bit2=retransmit（`0x04`）、bit3..7=parity（本帧校验片数 `m`，`0` = 旧发送端未写） |
| 2 | 2 | `reserved` | 发送端写 0，接收端忽略 |
| 4 | 4 | `agent_id` | **明文**，用于查找该 agent 的密钥 |
| 8 | 4 | `frame_seq` | **明文** |
| 12 | 2 | `frag_idx` | 分片下标 |
| 14 | 2 | `frag_cnt` | 本帧分片总数 |
| 16 | 2 | `ext` | 多 FEC 块尾块描述：低 8 位尾块数据片 `k`，bit8..12 尾块校验片 `m`；0 表示旧发送端固定 255 片/块，高位保留写 0 |
| 18 | N | `payload` | 密文，单包 ≤ 1200 字节 |

常量与约束：

| 常量 | 值 | 说明 |
|---|---|---|
| `SCREEN_UDP_HEADER_LEN` | 18 | 头长度（字节） |
| `SCREEN_UDP_MAX_PAYLOAD` | 1200 | 单包密文上限（字节） |
| `SCREEN_UDP_MAX_DATAGRAM_LEN` | 1218 | 单包总长上限（18 + 1200） |
| `SCREEN_UDP_MAX_FRAGMENTS` | 4080 | 单帧分片上限（16 个 255 片 FEC 块），等于 `SCREEN_REASSEMBLY_MAX_SHARDS` |

前 16 字节（含 `agent_id`、`frame_seq`）必须明文：接收端要先读 `agent_id`
才能取密钥解密 payload，这是设计约束不是疏漏。

### 11.3 控制报类型与载荷

| type | 名称 | flags | 载荷 | 用途 |
|---|---|---|---|---|
| 0 | data | 见位定义 | 密文分片 ≤ 1200 B | H.264 码流分片 |
| 1 | nack | 0 | `[round u8][count u8][frag_idx u16 BE] × count` | 请求重传缺失分片 |
| 2 | idr_req | 0 | `[last_idr_seq u32 BE]`（4 字节） | 请求新的关键帧 |
| 3 | keepalive | 0 | 空 | 保活心跳 |

控制报的固定头字段：`type` 按上表，`flags = 0`，`frag_idx = 0`，
`frag_cnt = 1`；`frame_seq` 对 NACK / IDR 请求指向目标帧。

控制报载荷同样走 `seal()` 加密（头保持明文），上表「载荷」栏写的是解密后的明文结构。

### 11.4 FEC（前向纠错）

| 项 | 值 | 出处 |
|---|---|---|
| 有限域 | GF(256)，本原多项式 `0x011D` | `fec.rs` |
| 帧长前缀 | 4 字节 u32 大端（原文长度，用于裁掉末片填充） | `fec.rs` |
| P 帧默认 | `RS(11,2)`，13 片，带宽 +181‰（约 +18%） | `fec.rs` |
| P 帧激进 | `RS(11,3)`，带宽 +27% | `fec.rs` |
| I 帧默认 | `RS(104,21)`，125 片，带宽 +201‰（约 +20%） | `fec.rs` |
| I 帧激进 | `RS(104,31)`，带宽 +30% | `fec.rs` |
| 参数上限 | `k + m ≤ 255`，单片 ≤ 1200 B | `fec.rs` |
| 顺序 | 明文分片 → FEC 编码 → AES-CTR 逐包 → UDP | §4.2 |
| 自适应 | 丢包 EMA 平滑权重 1/8，≥ 30‰（3%）切激进 | `FecAdaptor` |
| 兼容规则 | legacy-first：按原档位切出的单片 ≤ 1200 B 就**不扩片**，13 / 125 片契约不变 | `FecProfile::fit` |
| 动态扩片 | 只有单片 > 1200 B 才扩：`k = ceil((4 + len) / 1200)`，`m = clamp(ceil(k × 原档位冗余‰ / 1000), 2, 31)` | `FecProfile::fit` |
| 线上参数 | `m` 写进每个数据报 `flags` bit3..7；接收端 `k = frag_cnt - m` | `udp_header.rs` |
| 实测例 | Specter 1080p IDR 168,488 B → `RS(141,29)`，170 片，单片 1195 B | `fec.rs` 单测 |

**注意**：ROADMAP 5.3 里的 `K=8, M=1..4` 是早期通用描述，与当前实现不一致；
实现以 `common/src/screen/fec.rs` 的 `FecProfile` 常量为准。

**为什么必须扩片**：旧档位把 `k` 写死成 11 / 104，Specter 1080p 关键帧实测
168,488 B，按 104 片切出 1621 B/片，超过 `SCREEN_UDP_MAX_PAYLOAD`（1200 B）后
`encode()` 直接报 `FrameTooLarge`，整帧丢弃——真机表现为 20 s 只有 16 帧、
fps 0.8、零关键帧、4.6 s 空窗。动态扩片把同一帧切成 141 + 29 = 170 片、
单片 1195 B，正常上线。

**双向兼容**：发送端写 `flags` bit3..7；旧接收端用 `flags & 0b111` 取标志位，
天然看不见这 5 位，行为不变。新接收端读 `parity == 0` 时判定对端是旧版本，
回退「按 `frag_cnt` 反查四组固定参数」的老路径。因此新旧任意组合都能解小帧，
新发新收能解大帧，只有「旧发送端 + 大帧」仍会失败（旧端本来就发不出去）。

**多 FEC 块大帧（>268,796 B）**：最多 16 块；前 n-1 块固定 `RS(224,31)=255` 片，
最后一块按 `k = clamp(ceil((4 + chunk_len) / 1200), 1, 224)`、`m = clamp(ceil(k×31/224), 2, 31)`
取变长档位，小尾块不再补满 255 包（1 B 尾块从 255 包降到 3 包）。块内独立带 4 字节
帧长前缀，UDP 头 `frame_seq` 与全局 `frag_idx/frag_cnt` 保持整帧语义；`ext` 字段
在每个数据报里重复尾块 `(k,m)`，新接收端按 `full_blocks × 255 + k + m` 分块解码后
顺序拼接。`ext=0` 时（旧版多块发送端）回退固定 255 片/块解码。旧接收端
（`u8` 时代 `frag_cnt≤256`）遇到 `frag_cnt>256` 会按 `TooManyShards` 丢弃并依赖
后续 IDR；大帧能力需要两端都升级。16 块上限约 4.3 MiB，覆盖 4K 高复杂度 IDR。

### 11.5 NACK（重传兜底）

| 项 | 值 |
|---|---|
| 最大缺失片数 | 普通帧 64（`SCREEN_NACK_MAX_MISSING`）；大帧 255（`SCREEN_NACK_LARGE_FRAME_MAX_MISSING`，受 count u8 限制） |
| 最大轮数 | 普通帧 1（`SCREEN_NACK_MAX_ROUNDS`）；大帧 2（`SCREEN_NACK_LARGE_FRAME_MAX_ROUNDS`） |
| 载荷头 | 2 字节（`round` u8 + `count` u8） |
| 表项 | 2 字节（`frag_idx` u16 大端） |
| 触发条件 | 只有 FEC 解不出的帧才进 NACK |

### 11.6 IDR 请求

| 项 | 值 |
|---|---|
| 报类型 | `type = 2` |
| 载荷 | 4 字节 `last_idr_seq`（u32 大端） |
| 哨兵值 | `u32::MAX` 表示「从未请求过」 |
| 退避 | 200 ms（1 RTT，`SCREEN_IDR_REQUEST_BACKOFF_US`） |
| 上限 | 3 次（`SCREEN_IDR_REQUEST_MAX_ATTEMPTS`） |

> 接收端丢帧后若目标帧序号长期不变（teamserver 从不发送视频帧，`next_send_seq`
> 恒为 0），只应调用 `ScreenChannel::reset_idr_request_state()` 清除同帧去重与
> 退避门控，**不得** `reset` 整条通道：后者会清空在途重组帧与重传缓冲，在
> 200ms RTT 链路上把一次丢帧放大成持续丢帧。

### 11.7 保活与判死

| 项 | 值 |
|---|---|
| 心跳类型 | `type = 3`，空载荷 |
| 发送间隔 | 10 秒（`SCREEN_KEEPALIVE_INTERVAL_US = 10_000_000`） |
| 补心跳规则 | 期间发过任意数据报就顺延，有流量时不额外补心跳 |
| 判死阈值 | 连续 3 个间隔（30 秒，`SCREEN_KEEPALIVE_TIMEOUT_US`）收不到对端任何数据报 |
| 时钟来源 | 调用方传入单调微秒 `now_us`，纯数据层不读系统时钟 |

### 11.8 重组时限与通道容量

| 常量 | 值 | 含义 |
|---|---|---|
| `SCREEN_FRAME_DECODE_DEADLINE_US` | 30 ms | 收齐或超时后尝试 FEC 解码；大帧按 `(frag_cnt-255)×600µs` 追加（1020 片约 642 ms）；过时限后补到新片且缺口缩小会再次触发 FEC 重试 |
| `SCREEN_FRAME_DROP_TIMEOUT_US` | 200 ms | 帧重组超时后丢弃；大帧按 `(frag_cnt-255)×1500µs` 追加（1020 片约 1.73 s） |
| `SCREEN_REASSEMBLY_REORDER_TOLERANCE_FRAMES` | 4 | 允许相邻帧乱序到达的最大帧序号差；落后超过 4 帧才判 `StaleFrame`，且静默计数不逐片记 WARN |
| `SCREEN_REASSEMBLY_MAX_PENDING_FRAMES` | 8 | 同时挂起的帧上限 |
| `SCREEN_REASSEMBLY_MAX_SHARDS` | 4080 | 单帧分片上限（16 块 × 255 片） |
| `SCREEN_REASSEMBLY_MAX_PENDING_BYTES` | 8 MiB | 单 agent 未完成分片总字节上限，超限淘汰最旧帧 |
| `SCREEN_CHANNEL_POLL_TICK_US` | 5 ms | 通道状态机推进节拍 |
| `SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS` | 6144 | 发送队列深度上限（4080 最大帧 + P 帧余量） |
| `SCREEN_RING_MAX_BYTES` | 8 MiB | 重传环字节上限，保证最大多块帧完整可重传 |
| `SCREEN_CHANNEL_COMPLETED_MEMORY` | 32 | 已完成帧记录数 |
| `SCREEN_CHANNEL_MAX_FRAME_NOTES` | 32 | 每帧备注上限 |
| `SCREEN_UDP_RECV_BUFFER_LEN` | 2048 B | 收包缓冲 |
| `SCREEN_TRANSPORT_MIN_WAIT_US` / `MAX_WAIT_US` | 1 ms / 1 s | 单拍等待区间 |

### 11.9 加密与计数器

| 项 | 值 |
|---|---|
| 算法 | AES-256-CTR，仅加密 payload，头保持明文 |
| 密钥 | `HKDF-SHA256(salt = "screen-udp", info = agent_id 的 4 字节大端, ikm = 会话密钥)` |
| IV | 8 字节 nonce 放在 IV 低 64 位，`block_offset = 0` |
| 计数器 | `ctr_nonce(frame_seq, frag_idx) = (frame_seq << 16) | frag_idx`，每包唯一 |
| 断言 | `frag_idx < frag_cnt ≤ SCREEN_UDP_MAX_FRAGMENTS (4080)` 由包头编解码拦截；`frame_seq` 会话内单调，回绕前必须换密钥 |
| 重传 | 只置 `retransmit` 位，**不重新加密** |

---

## 12. teamserver 端口配置

以下配置项已实现，以 `teamserver/src/main.rs`、`teamserver/src/screen_udp.rs`、
`teamserver/src/api/health.rs` 的实际代码为准。

### 12.1 监听与公告

| 配置 | 类型 | 默认值 | 优先级 | 说明 |
|---|---|---|---|---|
| `SCREEN_UDP_BIND` | 环境变量 | `[::]:2601`（双栈；禁用 IPv6 时退回 `0.0.0.0:2601`） | CLI `--screen-udp-bind` > 环境变量 > 默认 | UDP 监听地址，支持 IPv4/IPv6（`[::]:2601`、`[::1]:2601` 或裸 `::1:2601`）；非法值记 warn 并回退默认 |
| `SCREEN_UDP_ADVERTISE_HOST` | 环境变量 | 空串 | CLI `--screen-udp-advertise-host` > 环境变量 > 默认 | 公告给 agent 的主机名，支持 IPv6 字面量（`::1` 或 `[::1]`）；空串表示 master 复用当前 HTTP(S) 连接主机名 |

补充规则：

- 端口 `2601` 定义在 `teamserver/src/screen_udp.rs` 的 `DEFAULT_SCREEN_UDP_PORT`。
- 绑定端口配置为 `0` 时，由系统分配临时端口，绑定成功后用
  `set_screen_udp_advertised_port()` 回写真实端口，健康接口返回的是真实端口。
- 公告主机在 `trim` 后为空即视为空串，不做 DNS 解析。
- 进程内只跑一条屏幕流 UDP 监听；端点信息是进程级单例。
- **IPv6**：屏幕 UDP 默认通配 IPv6 绑定显式关闭 `IPV6_V6ONLY`，同一 socket 同时接收
  IPv4 映射包与 IPv6 包；Specter 发端按解析出的 peer 地址族绑定 `0.0.0.0:0` 或 `[::]:0`。
  HTTP 监听 `HostBind` 支持 `[::]` / `[::1]`（裸 `::` 会自动补方括号），`Hosts` 与 Rust
  payload 回调 URL 支持带/不带方括号的 IPv6；自动签发自签证书会把 IPv6 写入 IP SAN。
  SOCKS5 与反向端口转发仍是 IPv4-only。

### 12.2 状态接口新增字段

`GET /api/v1/health` 新增两个字段，供 master 组装 2590 扩展载荷：

| 字段 | 类型 | 含义 |
|---|---|---|
| `screen_udp_port` | `u16` | 当前公告端口；绑定 0 端口时是系统分配的真实端口 |
| `screen_udp_host` | `String` | 公告主机；空串表示复用当前 HTTP(S) 连接主机名 |

master 侧消费：

- `master/src/lib/useServerStatus.ts` 读取 `health.screen_udp_port ?? null` 与 `health.screen_udp_host ?? null`。
- `master/src/pages/Screen.tsx` 把 `screenUdpEndpoint` 传给 `startScreenStream()`；
  端点缺失或非法时 agent 回落旧行为（回连地址 + 2601）。

### 12.3 资源与回收

| 常量 | 值 | 含义 |
|---|---|---|
| `SCREEN_UDP_MAX_TRACKED_AGENTS` | 256 | 同时跟踪的 agent 上限，超出后新包丢弃并记日志 |
| `SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US` | 60 秒 | 通道空闲多久后释放（心跳 10 s、判死 30 s，再留 3 个周期余量） |

---

## 13. 输入通道（2600）

> 「看画面」走 2590 / UDP（§1–§12），「操作画面」走 **TCP 命令通道 2600**
> （`DemonCommand::CommandInput`，定义见 `common/src/demon/commands.rs`）。
> 两条通道互不复用：码流永远单向下行，键鼠永远走命令通道上行。

### 13.1 为什么不塞进屏幕码流

`common/src/screen/channel.rs:275-276` 明确写着：一个 `ScreenChannel` 对应一条
「agent ↔ 观看端」的单向推流会话，反向控制走 TCP 注入通道，不经过本结构。

UDP 侧同样走不通：`common/src/screen/udp_header.rs:114-143` 只认
`Data / Nack / IdrRequest / KeepAlive` 四种类型，未知类型 `from_wire` 直接返回
`None`；而且 `core/src/screen_udp.rs:531` 与 `:591` 注明 `next_send_seq` 恒 0，
在同类型下新增多包会复用 AES-CTR keystream。结论：输入不碰 UDP，全部走 2600。

### 13.2 线上格式

所有多字节整数一律**大端（big-endian）**，与 UDP 数据报头、剪贴板长度字段保持一致：

```text
[seq u32][count u8][events...]
```

| 字段 | 类型 | 含义 |
|---|---|---|
| `seq` | `u32` | 批次序号，发送端自增；只用于日志与调试，不参与重放去重 |
| `count` | `u8` | 本批事件条数，取值 1..=32 |
| `events` | 变长 | 按出现顺序排列的事件体，布局见 13.3 |

批次头固定 5 字节（`INPUT_BATCH_HEADER_LEN`）。单批上限 32 条
（`INPUT_BATCH_MAX_EVENTS`），超过时发送端必须拆批，接收端整批拒绝。

### 13.3 事件表

| tag | 名称 | 事件体字节 | 取值约束 |
|---|---|---|---|
| `1` | `mouse_move_abs` | `[x u16][y u16]` | 归一化坐标 0..=65535；Windows 直接对应 `MOUSEEVENTF_ABSOLUTE` 的取值范围 |
| `2` | `mouse_button` | `[btn u8][down u8]` | `btn` 1..=5（见 13.4）；`down` 只能 0 / 1 |
| `3` | `wheel` | `[delta i16]` | 单位 120（Windows `WHEEL_DELTA`）；正数=向上 / 向前 |
| `4` | `key` | `[vk u16][down u8]` | `vk` 不能为 0；`down` 只能 0 / 1 |
| `5` | `text` | `[len u16][utf8]` | `len` 是 UTF-8 字节数，1..=65535；空串不合法 |
| `6` | `mouse_move_rel` | `[dx i16][dy i16]` | **可选扩展**（M4-I1 相对指针模式），单位像素；v1 文档原始事件表里没有它 |

> `tag 6` 是扩展项：旧接收端读到未知标签会整批拒绝，所以发送端只有在双方都
> 声明支持时才应使用。当前 master 前端只发 1–5，绝对移动仍是主路径。

文本长度上限写死 65535 字节（`INPUT_TEXT_MAX_BYTES`），主因是线上 `len` 是
`u16`。发送端按**码点**切分（`splitTextEvents`），不会把多字节字符从中间截断。

### 13.4 鼠标键与滚轮：协议 / X11 / Win32 三表对照

协议统一用一套编号，两个 agent 各自换算：

| 语义 | 协议 `btn` | X11 按钮号（Phantom） | Win32 标志（Specter） |
|---|---|---|---|
| 左键 | `1` | `1` | `MOUSEEVENTF_LEFTDOWN` / `LEFTUP` |
| 右键 | `2` | `3` | `MOUSEEVENTF_RIGHTDOWN` / `RIGHTUP` |
| 中键 | `3` | `2` | `MOUSEEVENTF_MIDDLEDOWN` / `MIDDLEUP` |
| 侧键 X1 | `4` | `8` | `MOUSEEVENTF_XDOWN` / `XUP`，`mouseData = XBUTTON1(1)` |
| 侧键 X2 | `5` | `9` | `MOUSEEVENTF_XDOWN` / `XUP`，`mouseData = XBUTTON2(2)` |

X11 与协议只有左键编号相同（都是 1），中键与右键正好相反，必须显式转换；
Phantom 在 `agent/phantom/src/command/input.rs` 的 `x11_button()` 里做这件事。

滚轮同理：

- Windows：`MOUSEEVENTF_WHEEL`，`mouseData` 直接写 `delta`，负数按二进制补码
  传入（`-120` → `0xFFFFFF88`），系统按 `WHEEL_DELTA = 120` 解释。
- X11：折算成「格」，正数按按钮 `4`（上）、负数按按钮 `5`（下），每格一次
  「按下 + 抬起」。一格起步、单事件最多 20 格（`MAX_WHEEL_STEPS`），
  避免一条 i16 极值在目标桌面刷出上百个事件。

坐标换算：Windows 用 `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` 原样吃
0..65535；Phantom 读 `XDisplayWidth / XDisplayHeight`，按 `value * (extent - 1) / 65535`
落到像素，让 65535 恰好吃满最后一个像素。

### 13.5 回执语义

**成功不回执。** 输入按 16 ms 合批下发，最高约 62.5 批/秒；每批都回一条
callback 会把 agent 控制通道刷满，操作反而变卡。

- core 侧 handler（`core/src/dispatch/screen_input.rs`）恒返回 `Ok(None)`：
  空回执记 `debug`，非空回执记 `warn` 并附长度。这样不会让
  `dispatcher_runtime` 每批刷 `UnknownCommand`。
- Specter 成功走 `DispatchResult::Ignore`；解码失败、`SendInput` 注入条数不符
  才回错误文本（例如桌面被锁或 UIPI 拦截）。
- Phantom 成功只写 `debug`；解码失败或 XTest 注入失败回 `PendingCallback::Error`，
  让前端能提示用户，而不是静默丢事件。

### 13.6 前端节奏与「不粘键」约定

`master/src/lib/useScreenInput.ts` 的三条硬约束：

1. **合批 + 串行**：`INPUT_FLUSH_INTERVAL_MS = 16` 内的同类事件合一批，
   超过 32 条由 `chunkInputEvents` 拆批，逐批 `await`，绝不并发下发——
   并发会让目标端收到乱序的按下 / 抬起，表现为粘键。
2. **不粘键**：ESC、`window.blur`、`document.visibilityState === "hidden"`、
   切换目标 agent、关闭控制、组件卸载，都会调用 `releaseAllBatches()`。
   释放不是单批：按键多于 32 个时按 32 条拆成多批，全部串行发完。
   换目标时还会把旧目标上仍按着的键在**旧 agentId** 上释放。
3. **不阻塞页面**：单批失败只回调 toast，并按 `INPUT_ERROR_THROTTLE_MS = 2000`
   节流，不停流、不抛异常。

键盘范围：控制态下整页键盘都属于目标机（绑在 `window` 上），只有画布内的
鼠标事件绑在 canvas 上。输入法组合期间（`compositionstart` 到
`compositionend`）不发送逐键事件，上屏时整段走 `text` 事件，中文 / 日文都
走这条路径。右键菜单在控制态被 `preventDefault()` 让位给目标机。

### 13.7 下发字段与校验

core 在 `core/src/agent_tasks/command_enc/mod.rs` 的 `encode_input_payload()`
（`:260`）里拦下 2600，先于 `raw_task_payload()`：

| 字段 | 说明 |
|---|---|
| `InputBatchBase64` | 首选字段名（`:36`） |
| `PayloadBase64` | 兼容别名（`:43`），给既有 `agentExec` 调用方复用 |

优先级：`InputBatchBase64` 存在时忽略 `PayloadBase64`。取到后 base64 解码，
再交给 `common::input::decode` 做**严格校验**：批次头长度、`count` 与实际事件数
是否一致、标签是否已定义、鼠标键编号、布尔字节、坐标 / 相对位移范围、
文本 UTF-8 与长度、尾部多余字节。任一不合法直接拒绝下发，不静默丢字段。

### 13.8 日志约定

| 位置 | 级别 | 内容 |
|---|---|---|
| core 下发 | `debug!` | `seq` / 事件数 / 字节数。62.5 Hz 的 INFO 会刷爆日志 |
| core 回执 | 空 `debug` / 非空 `warn` | 非空回执附长度 |
| Specter 收到 | `debug!` | `seq` / 事件数 |
| Specter 注入 | `debug!` | 展开后的 `INPUT` 条数 |
| Phantom 收到 / 注入 | `debug!` / `warn!` | 成功的 display、失败原因 |
| Tauri 命令 / 页面 | `info` | 会话级：开始控制、停止控制、切换目标 |

排查口径：开 INFO 能看到「谁在什么时候接管了哪台机器」，开 DEBUG 才能看到
逐批输入；生产默认 INFO 不会因为鼠标移动把日志写爆。

### 13.9 实现位置速查

| 层 | 文件 |
|---|---|
| 协议编解码（Rust） | `common/src/input/codec.rs`、`common/src/input/batch.rs`、`common/src/input/state.rs`、`common/src/input/keymap.rs` |
| core 下发校验 | `core/src/agent_tasks/command_enc/mod.rs:36`、`:105`、`:260` |
| core 回执 handler | `core/src/dispatch/screen_input.rs`（注册于 `core/src/dispatch/dispatcher_registration_io.rs`） |
| Specter 注入 | `agent/specter/src/dispatch/input.rs`（`SendInput`） |
| Phantom 注入 | `agent/phantom/src/command/input.rs` + `input/display.rs` + `input_text.rs` + `input_text/keysym.rs`（XTest） |
| Tauri 透传 | `master/src/lib/agentApi.ts` 的 `sendScreenInput()`（复用 `agentExec`，`wait: false`） |
| 前端编码 | `master/src/lib/screenInput.ts` |
| 前端键表 / 记账 | `master/src/lib/screenInputKeys.ts` |
| 前端按键意图 | `master/src/lib/screenInputIntent.ts` |
| 前端采集 / 发送 | `master/src/lib/useScreenInput.ts` |
| 页面控制态 | `master/src/pages/Screen.tsx` + `master/src/pages/screen/*` |

### 13.10 平台边界

- **Specter（Windows）**：`SendInput` 全量支持；按 64 条 `INPUT` 分片提交
  （`SEND_INPUT_CHUNK_EVENTS`），保住批内顺序。UIPI 拦截（目标窗口权限更高）
  时 `SendInput` 返回条数不足，会走错误回执。
- **Phantom（Linux / X11）**：XTest 只对 X11 会话生效。Wayland 原生窗口收不到
  注入事件（跑在 XWayland 里的应用仍可用），与 `screenshot.rs` 的 X11 截屏
  限制一致，UI 侧在能力判定时提示。
- **Archon / Demon**：不支持 2600；前端按家族隐藏「接管键鼠」开关。
  能力判定在 `master/src/lib/screenCapability.ts`，`supportsScreenInput` 与
  `supportsScreenStream` **分开判定**——Phantom 没有 2590 推流但有 2600 注入。

---
## 14. 剪切板通道（2610）

### 14.1 定位

2610 = `DemonCommand::CommandClipboard`，屏幕页在拿到目标会话后直接下发的
一次性请求。它**不走 UDP 屏幕 lane**，也不与 2590 推流绑定：目标只要在线，
即使家族只能出 2510 单张截图（Phantom），也能读写剪切板。

已实现家族：

| 家族 | 实现 | 说明 |
| --- | --- | --- |
| Specter（Windows） | Win32 剪贴板 API（`OpenClipboard` / `GetClipboardData` / `SetClipboardData`） | 全量支持 |
| Phantom（Linux） | X11 `CLIPBOARD` 选区 | 仅 X11 / XWayland |
| Archon / Demon | 无 | 前端按家族隐藏入口 |

### 14.2 线上布局

请求与响应共用同一个固定头：

```
[tag u8][len u32 BE][utf8 正文 len 字节]
```

- `tag`：请求里是操作码，响应里是状态码；
- `len`：正文的 UTF-8 字节数，**不是字符数**；
- 固定头 5 字节，正文可以为空（`Get` 请求、空剪切板回执）；
- 单次正文上限 `CLIPBOARD_MAX_BYTES = 256 * 1024` 字节，超限在发送端
  直接拒绝，不占用一次往返。

常量与实现同源：

| 侧 | 文件 |
| --- | --- |
| Rust 协议定义 | `common/src/clipboard/codec.rs` |
| Rust 单测 | `common/src/clipboard/tests.rs` |
| 前端编解码 | `master/src/lib/clipboardCodec.ts` |
| 前端单测 | `master/src/lib/clipboardCodec.test.ts` |

### 14.3 请求操作码

| 值 | 名称 | 正文 | 含义 |
| --- | --- | --- | --- |
| `0` | `Get` | 必须为空 | 读取目标机器当前剪切板文本 |
| `1` | `Set` | 目标文本 | 把正文写入目标机器剪切板 |

`Get` 携带非空正文属于协议错误：core 在 `encode_clipboard_payload()` 里
用 `decode_request` 复核时直接拒绝，返回
`AgentCommandError::InvalidClipboardRequest`，不会下发到 agent。前端
`encodeClipboardRequest()` 同样会在本地抛 `RangeError`。

### 14.4 响应状态码

| 值 | 名称 | 回执 `kind` | 回执 `message` |
| --- | --- | --- | --- |
| `0` | `Ok` | `Good` | 剪切板操作成功 |
| `1` | `UnsupportedPlatform` | `Info` | 当前平台不支持剪切板 |
| `2` | `TooLarge` | `Error` | 文本超过 256 KiB 上限 |
| `3` | `Failed` | `Error` | 剪切板操作失败 |

`kind` 决定前端 Toast 语气：`Good` → 绿、`Info` → 黄、`Error` → 红。
`output` 字段统一放 `response.text`：成功时是读到的正文，失败时是 agent
给出的具体原因（例如 X11 打开 display 失败的错误串）。

### 14.5 下发路径

```
Screen.tsx
  → useClipboardPanel → useScreenClipboard.run()
  → sendClipboard(agentId, "get" | "set", text)
  → agentExec({ commandId: "2610", payloadBase64, wait: false })
  → Tauri agent_exec → CoreCommand::SessionCommand
  → core command_enc::encode_clipboard_payload()
       · 读 ClipboardBase64，缺失时回落到别名 PayloadBase64
       · base64 解码 → clipboard::decode_request() 严格复核
       · 通过后原样下发同一份字节（不二次编码）
  → agent 分派 CommandClipboard → 平台实现
```

字段名：专用键 `ClipboardBase64`，兼容别名 `PayloadBase64`（Tauri 的
`agent_exec` 目前写的是后者）。两者只能出现一个；都缺失时报
`MissingField { field: "ClipboardBase64" }`。

### 14.6 平台边界

- **Specter**：`OpenClipboard` 可能被其他进程短暂占用，实现里带重试；
  写文本使用 `CF_UNICODETEXT`，写入后立刻 `CloseClipboard`。
- **Phantom**：只在存在 `DISPLAY` 且能连上 X server 时工作。没有
  `DISPLAY` 直接回 `UnsupportedPlatform`，不做 `:0` / `:99` 猜测。
- **Phantom 的 Set 只保持 30 秒**：X11 剪切板是「选区所有权」模型，
  agent 写入后必须自己继续扮演 owner 并响应 `SelectionRequest`；
  实现里保留 30 秒（`SET_HOLD_SECONDS = 30`），超时后内容可能被清空。
  需要长期保存的内容请让操作员在本机粘贴一次。
- **Wayland 原生会话**：读不到也写不进系统剪切板（XWayland 下的应用
  仍可用）。前端按家族显示入口，真正的平台判定以 agent 回执为准。
- 只支持纯文本。图片、文件列表、富文本一概不解析。

### 14.7 回执与前端呈现

- core 的 `core/src/dispatch/clipboard.rs::handle_clipboard_callback`
  解码回执后调用 `broadcast_and_persist_agent_response`，**先写
  `ts_agent_responses` 再广播**，因此刷新页面或用游标重拉仍能拿到。
- 前端轮询模型与 2510 截图一致：先读一次 `agent_output` 取最后一行 id
  作为 baseline，再下发，然后每 1 秒拉一次，只认
  `command_id === 2610 && id > baseline` 的最新一条，总时限 15 秒。
- 页面不回读原始字节：状态已经由 core 翻成 `response_type` 与中文
  `message`，`decodeClipboardResponse()` 仅用于单测和故障排查。
- 面板里的字节计数用 `TextEncoder` 按 UTF-8 计算，与协议上限同口径。

### 14.8 不在 v1 范围

**文件复制粘贴不做。** 2610 只承载文本。文件传输继续走既有的 4.10
（上传）/ 9.9（下载）文件通道，由操作员显式选择路径；不实现
「复制文件 → 目标粘贴」这类隐式文件搬运。

---