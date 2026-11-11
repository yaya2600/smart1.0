# S11 屏幕流端到端联调：进度与验收清单

> 状态：**S11 端到端验收完成（2026-10-24）：采集 → 编码 → teamserver → WebSocket → canvas 全链路实测通过；断开会话自愈与 2590 启停序号复位已补齐。**
> 关联：`docs/SCREEN-STREAM-PROTOCOL.md` §S11、`docs/ROADMAP-v0.2.md`

---

## 1. 已完成

| 模块 | 文件 | 说明 |
|---|---|---|
| 采集 → 转换 → 编码单步管道 | `agent/specter/src/screen/stream.rs` | `pump()` 每次最多推进一帧，返回可发送的 `ScreenFrame` 列表 |
| 2590 命令与推流节拍 | `agent/specter/src/agent/screen_bridge.rs` | `start` / `stop` 解析、目标 30 fps 节拍（采集阻塞 + 补差）、连续 30 次失败自动停流 |
| 两条主循环接入 | `agent/specter/src/agent/legacy_loop.rs`、`ecdh_loop.rs` | Legacy 与 ECDH 共用同一份 `screen_bridge` |
| 静帧复用 | `agent/specter/src/screen/stream_idle.rs` | 桌面静止时按 2 fps 复送上一张 NV12 纹理，避免新订阅者黑屏 |
| 失效退避 | `agent/specter/src/screen/stream_rebuild.rs` | 2 / 4 / 8 / 16 / 30 秒指数退避，5 个单测 |

## 2. 本轮修复：`ACCESS_LOST` 导致的内存爆炸

**现象**：agent 运行数分钟后进程私有内存涨到 30.8 GB，编码器报 `E_OUTOFMEMORY`，画面断流。

**证据**：agent INFO 日志连续出现「桌面复制会话失效」，间隔约 40 ms（即主循环每一拍），与内存曲线同步上涨。

**根因**：旧实现每拍重建整条管道（D3D11 设备 + NV12 转换器 + MF 编码器）。`ACCESS_LOST`
在锁屏 / 切分辨率 / UAC 安全桌面下会持续很久，于是每 40 ms 泄漏一整套显存对象。

**修复**（`agent/specter/src/screen/stream.rs:321`）：

1. 失效后进入指数退避，退避期内只打 `debug` 日志，不创建任何 GPU 对象；
2. 恢复时优先在原地 `DxgiCapture::rebind()`（`agent/specter/src/screen/dxgi_capture.rs:266`），
   只换 `IDXGIOutputDuplication`，复用现有 D3D11 设备；
3. 只有宽 / 高 / 旋转变化时才重建转换器与编码器（`rebuild_pipeline_components`，`stream.rs:405`）；
4. 重绑失败不再向上返回 `Err`（旧逻辑累计 30 次失败会直接停流），改为等下一个退避窗口；
5. 真正抓到帧或明确返回 `NoChange` 才清零退避（`stream.rs:244`、`stream.rs:251`）。

## 3. 已验证（本机，2026-10-23）

| 项 | 命令 | 结果 |
|---|---|---|
| 编译 | `cargo check -p specter --target x86_64-pc-windows-msvc` | 通过 |
| 单测 | `cargo test -p specter --lib --target x86_64-pc-windows-msvc -- --test-threads=1` | **591 passed / 0 failed**（50.91s） |
| 库 clippy | `cargo clippy -p specter --lib --target x86_64-pc-windows-msvc` | 0 warning |
| release 构建 | `cargo build --release -p specter --target x86_64-pc-windows-msvc` | 通过 |
| 联调（部分） | 下发 `2590 start` 后读 agent 日志 | agent `0x27D1A6F7` 上线，管道 `3440x1440`、软件编码 `H264 Encoder MFT` 启动成功 |

### 3.1 软件编码器内存修复（2026-10-23 实测）

**根因**：系统 `mfH264Enc.dll` 在 `SetOutputType` 时按当时生效的码控参数预建内部帧池；
旧代码先协商类型、后写 `ICodecAPI`，导致按默认 UnconstrainedVBR 建池，
3440×1440 预占约 1.2 GB。

**修复**：`agent/specter/src/screen/mf_software_encoder.rs` 的 `configure_candidate`
改为先 `apply_codec_options()`，再 `SetOutputType` / `SetInputType`。

| 分辨率 | 修复前私有提交内存 | 修复后 |
|---|---:|---:|
| 1280×720 | 308.5 MB | **89.6 MB** |
| 1920×1080 | — | 151.3 MB |
| 2560×1440 | — | 220.9 MB |
| 3440×1440 | **1244.7 MB** | **284.1–284.7 MB** |

首帧验证：`packets=1`、`bytes=15213`、`keyframe=true`，
Annex-B 头 `00 00 00 01 09 10`（SPS/PPS 正常）。720p 同探针 `bytes=3249`。

## 4. 当前阻塞：本机 DXGI 抓不到帧

`cargo run -p specter --example dxgi_diag --target x86_64-pc-windows-msvc` 的稳定输出：

```text
输出 0: \\.\DISPLAY17 attached=true rect=(0,0 3440x1440) rotation=1
DuplicateOutput1(BGRA8) 失败 hr=0x887A0004   （DXGI_ERROR_UNSUPPORTED）
DuplicateOutput1(FP16)  失败 hr=0x887A0004
DuplicateOutput(老接口)  成功
抓帧 0/1/2 失败 hr=0x887A0027               （DXGI_ERROR_WAIT_TIMEOUT）
```

同时 GDI 截图正常（3440x1440，能拍到桌面与窗口），动画测试窗口在动，说明**桌面本身在刷新，
是桌面复制会话不出帧**。

已尝试且无效：重启 DWM、`pnputil /restart-device` 重启显卡、`SC_MONITORPOWER` 唤醒显示器、
切换分辨率、关闭显示器超时、程序化移动鼠标。重启显卡后 `DuplicateOutput` 从 `E_ACCESSDENIED`
恢复为成功，但仍不出帧。

结论（据推测）：AMD 驱动在上一次硬编崩溃后进入降级状态，需要**整机重启**才能恢复桌面复制；
该现象与本轮代码改动无关（修复前同样抓不到帧）。

## 5. 重启后的验收步骤（按顺序执行）

1. `dxgi_diag`：期望输出 `抓帧 0/1/2 成功`。
2. `dxgi_rebind_probe`（`agent/specter/examples/dxgi_rebind_probe.rs`）：连续重绑 200 次；
   验收标准是私有内存增量 < 几十 MB，且不随重绑次数线性增长。
3. 起 teamserver（`target\debug\red-cell.exe --profile profiles\test.yaotl`）+ specter，
   下发 `2590 start`，用 master 看画面。
4. 每 10 秒采样一次 `PrivateMemorySize64`，连续观察 5~10 分钟：内存平稳、
   `captured_frames` 持续增长、日志不再出现 40 ms 间隔的重建。
5. 锁屏（Win+L）→ 解锁：日志应只出现 2/4/8/16/30 秒间隔的「仍在退避期」与「已重新绑定」，
   解锁后恢复出帧。

## 6. 验收指标

| 指标 | 采集方式 |
|---|---|
| 端到端延迟 | agent 与 master 时钟不同源，`capture_ts_us` 只能测「teamserver 收到 → 上屏」；完整延迟用屏幕上的毫秒计时器拍照比对 |
| 丢帧 | `ScreenStreamStats.received/published/dropped_no_subscriber/dropped_lagged/malformed`，每 5 s 一条 INFO（`teamserver/src/screen_stream.rs:105`） |
| 帧率 / 码率 | master 页面底栏 `stats.fps` / `stats.bitrateKbps` |
| 场景 | 静止桌面、拖动窗口、播放视频各 60 s，共 3 组 |

## 7. 环境事实

- 起服务前确认没有残留的 `red-cell` / `specter` / `master` 进程。
- `master` 启动：`cd master; pnpm tauri dev`（`npm` 不在 PATH）。
- 2026-10-23 复测：`AMDh264Encoder` 在 3440×1440 下可正常初始化并出帧，私有内存稳定
  171 MB（同期软件路径 284 MB），未复现 `0xC0000005`。`encoder.rs` 的
  `KNOWN_CRASHING_ENCODER_MARKERS` 仍默认跳过它，`SPECTER_SCREEN_HARDWARE=1` 可强制启用；
  解除前按第 8 节在干净环境复测。

## 8. AMD 硬件编码：黑名单已解除，硬件为默认路径

**结论（2026-10-23 复测）**：`AMDh264Encoder` 在 RX 580 / 3440×1440 上可正常工作，
之前记录的 `0xC0000005` 未复现。连续运行 4.7 分钟：

| 指标 | 实测值 |
|---|---|
| 私有内存 | 171.0 MB 全程不变（同期软件路径 284 MB） |
| submitted / encoded / skipped | 2166 / 1427 / 739 |
| in_flight | 0~1（全程） |
| dropped / submit_rejected | 0 / 0 |

每个采样点都满足 `submitted = encoded + skipped`，说明此前观察到的
「`submitted` 与 `encoded` 持续背离」**不是积压**：AMD VCE 对重复画面会回一个
零长度样本（`METransformHaveOutput` 且 `current_len == 0`），这些输入已经处理完毕，
不属于在途。旧统计把空样本算进在途量，才看起来像按 2 帧/秒线性泄漏。

**已修**：

1. `stream.rs` 的 `encode_fps` 改成窗口内增量。原来用累计码流段数除以 5 秒窗口，
   数值随运行时长单调上升（6.5 → 108），完全不具参考价值。
2. 统计新增 `skipped_frames`（编码器主动跳过的帧），并把 `in_flight` 修正为
   `submitted - encoded - skipped`。三者关系可直接在日志里对账。
3. `mf_encoder.rs` 新增 `empty_outputs` 计数，软件编码器恒为 0。

## 4. 本轮修复：桌面会话断开后画面冻结（2026-10-24）

**现象**：UI 收到的是最后一帧，画面完全不更新；`captured_frames` 冻结在 732，
`no_change_calls` 持续上涨，`encode_fps` 约 1.8（每秒重发约 2 帧旧画面）。

**根因**：`query session` 显示会话 1 为 `Disc`。断开状态下 DXGI 建立桌面复制
（`0x80070005`）、WGC `CreateForMonitor`（`0x80070057`）、GDI `BitBlt` 全部失效，
`WgcCapture::TryGetNextFrame` 不报错、只永久返回无新帧，`GraphicsCaptureItem::Closed`
也不触发。旧实现没有会话状态感知，采集管线永久停留在一个已经死掉的会话上。

**修复**：

1. 新增 `agent/specter/src/screen/stream_session.rs`：用
   `WTSQuerySessionInformationW(WTS_CURRENT_SESSION, WTSConnectState)` 每秒轮询会话状态，
   识别 `Inactive → Active` / `Active → Inactive` 跃迁，4 个单测覆盖。
2. `stream.rs` 在会话非活动时直接返回空：不空转、不重发旧帧、不要求前端重连。
3. 会话恢复时调用 `rebuild_pipeline(false)` 主动重建采集管线；失败每 2 秒重试一次。
   实测 `Inactive → Active` 后同一条 2590 流立即恢复出帧，无需重启 agent。
4. 2590 启停会让 `frame_seq` 从 0 重新计数：`ScreenFrameReassembler::reset()` +
   `ScreenFrameHub::reset(agent_id)` 在命令入队时复位，避免新流被判为陈旧帧丢弃。

**实测证据**（2026-10-24，本机会话 1）：

| 步骤 | 观测 |
|---|---|
| 会话 `Disc`，起流 | 看门狗 `state=Inactive`，无统计行、无帧产出 |
| `tscon 1 /dest:console` | 日志 `from=Inactive to=Active` → `采集管线已重建 capture="wgc"` |
| 重建后 | `captured_frames 0 → 10 → 16 → 147 → 159`，`dropped=0`，`in_flight=0` |
| 弹红色窗口 | canvas 平均色 `RGB(57,38,39) → RGB(174,14,15)`，窗口关闭后回落 |

**另一处教训**：React StrictMode 下屏幕页会挂载两次，第一次卸载的 stop 请求
会误杀第二条流的订阅。已用 `master/src/lib/screenStreamStopGuard.ts` 做 500 ms
延迟停止，并配单测。

### 2026-10-24：硬件编码默认化（回读输入）

**根因**：`MFCreateDXGISurfaceBuffer` 把 NV12 纹理直接包给 `AMDh264Encoder`
时，绝大多数输出样本是全 `0xFF` 的无效数据（日志报「缺少 Annex-B 起始码」），
不是初始化挂死。改成「STAGING 纹理回读 CPU → `IMFMediaBuffer` 送帧」后，
同一个硬件 MFT 恢复正常。

**实现**：

1. `Nv12Readback` 抽到 `mf_software_encoder.rs`，软硬件路径共用；硬件入口
   `MfH264Encoder::new_cpu_input()` 默认启用，`ScreenEncoder::new()` 走它。
2. `KNOWN_CRASHING_ENCODER_MARKERS` 保持为空（`encoder.rs` 单测断言）。
3. `SPECTER_SCREEN_SOFTWARE=1` 仍可强制软件编码。

**实测证据（本机 RX 580，3440×1440）**：

| 测试 | 结果 |
|---|---|
| `mf_encoder_probe`（硬件） | 送 128 帧 / 出 124 段，24.8 fps，回读 2.41 ms/帧，首段 Annex-B+SPS+PPS+IDR |
| 实时流 INFO 日志 | `hardware=true encoder="AMDh264Encoder"`，`copy_back_ms=2.19`，`submit_ms=3.83`，`in_flight=0~1`，`dropped=0` |
| `/ws/screen/BCBCFED3` 直连 | 6 秒收到 17 帧 / 540657 字节，其中 2 个关键帧；首字节标志=1，紧随 `00 00 00 01` |

**仍待办（不阻塞 S11 验收）**：

1. 动态画面长稳测试：播放视频 10 分钟，验收标准为 `in_flight` 保持个位数、
   内存不涨、`encode_fps` 接近 30。
2. ~~Windows 靶机 10.10.10.52~~ → 更正为 **10.10.10.57**，已于 2026-10-24 完成 RDP/WinRM 实测（见第 10 节）。

## 9. 本轮修复：前端选中离线会话导致画面像「死帧」（2026-10-24）

**现象**：master 屏幕页目标下拉停在历史会话 `a12cffa7`（标着「离线」），
状态角标「异常」，20 秒后弹出「屏幕流中断」；canvas 上仍保留着上一台机器的
旧画面，弹红色窗口后像素完全不变，看起来就是「屏幕是死的」。

**同时段的反证**：specter 日志 `captured_frames` 持续增长（1075 → 1363），
`delivered` 同步增长，`dropped=0`；切到在线会话 `2f74040d` 后立刻 4–6 fps。
说明采集、编码、teamserver、WS 全链路正常，问题只在前端选中了离线目标。

**根因**：`Screen.tsx` 的自动选中只判断「当前 id 是否还在列表里」，
不判断它是否还有心跳。会话在页面打开期间掉线后，选中项被永久保留：
WebSocket 连不上，canvas 不清理，旧帧就一直挂在舞台上。

**修复**：

1. 新增 `master/src/lib/screenTarget.ts` 的 `pickScreenTarget()`：未手动选择时，
   当前目标掉线会自动切到第一条在线会话；用户手动选过的目标不覆盖。9 个单测。
2. 离线目标不再建流（`streamAgentId = ""`）：不开本机回环代理、不发 2590
   start、不触发「20 秒没有收到帧」的误报。
3. 切换目标或目标转离线时 `clearRect` 清空画布；舞台居中显示
   「目标已离线，暂无实时画面」，角标改为「目标离线」，重连按钮禁用。

**实测证据**：

| 步骤 | 观测 |
|---|---|
| 修复前，选中 `a12cffa7` | canvas 3 秒内像素完全一致；弹红窗仍无变化 |
| 切到在线 `2f74040d` | 帧率 4–6 fps，首帧 484 ms |
| 弹红色窗口 | canvas 平均色 `RGB(64,44,45) → RGB(176,15,16)` |
| 关闭红色窗口 | 回落 `RGB(64,44,45)` |
| 手动选离线目标 | canvas 平均色 `0`，显示「目标已离线，暂无实时画面」，角标「目标离线」 |
| 刷新页面（无路由参数） | 自动选中 `2f74040d`，无「屏幕流中断」弹窗 |

**门禁**：`pnpm exec tsc --noEmit` 0 错误；`pnpm test` 89 passed / 0 failed。

## 10. 2026-10-24 靶机 10.10.10.57 复测（S11 收口）

> 靶机更正：此前记录的 10.10.10.52 作废，实际可用靶机是 **10.10.10.57**
> （WIN2025，只开 3389 RDP / 5985 WinRM）。该机显卡是
> `Red Hat QXL controller`（AdapterRAM=0），**没有硬件 H.264 编码单元**，
> 所以硬编只能在带 GPU 的本机验收；靶机负责验收兜底链路和会话恢复。

### 10.1 链路实测

| 项 | 证据 |
|---|---|
| agent 在线 | `AF539987`，Hostname `WIN2025`，ExternalIP `10.10.10.57`，PID 2856，Session 1 |
| 编码链路 | `capture="wgc" converter="cpu" hardware=false encoder="H264 Encoder MFT"` |
| WS 直连 | 8 秒 29 帧 / 55,459 字节 / 1 关键帧，3.62 fps；meta `avc1.4d401f` |
| 画面真实性 | PyAV 解码 23/23 帧成功，1024×768，内容是 WIN2025 桌面 + cmd 窗口 |
| 前端 | 编码 `avc1.4d401f` / 解码 `硬件`；4 fps；累计 3.5 MB / 1588 帧；首帧 1313 ms |

### 10.2 硬件解码坐实（本机 RX 580）

`mediaCapabilities.decodingInfo()` 在 WebView2 里对 H.264 一律返回
`supported=false`，不能当判据。改用 Windows GPU 引擎计数器：

```
\GPU Engine(*)\Utilization Percentage
pid_11464_..._eng_11_engtype_videodecode
```

pid 11464 是 master（pid 10652）的 WebView2 GPU 进程。三段配对采样：

| 阶段 | videodecode 利用率 |
|---|---|
| 停在 `#/screen` | 1.16% / 1.07% / 1.01% |
| 切到 `#/sessions` | 0.00% / 0.00% / 0.00% |
| 切回 `#/screen` | 1.17% / 1.17% / 1.44% |

离开屏幕页归零、回来恢复，说明解码确实由 D3D11 VideoDecode 引擎执行，
不是「只请求了 prefer-hardware」。

### 10.3 RDP 断开 → 恢复自动重建

用 `tsdiscon 1` 强制断开，再重新 RDP 登录。agent 日志（UTC）：

```
04:48:16.033427 INFO  stream_session: 桌面会话状态发生变化 from=Active to=Inactive
04:48:16.033513 WARN  stream: 桌面会话已断开，暂停抓帧并清空待发队列
04:49:11.437651 INFO  stream_session: 桌面会话状态发生变化 from=Inactive to=Active
04:49:11.437852 INFO  stream: 桌面会话已恢复，准备重建采集管线
04:49:11.685287 INFO  stream: 桌面会话恢复，采集管线已重建 capture="wgc"
```

重建耗时 **248 ms**。重建后 WS 恢复 3.62 fps，前端画面显示 RDP 桌面
（WIN2025 + cmd 窗口），不是冻结的旧帧。

### 10.4 3 分钟长稳采样

| 时刻 | agent 内存 | master 内存 |
|---|---:|---:|
| 12:50:22 | 82.8 MB | 1300 MB |
| 12:50:53 | 80.0 MB | 1300 MB |
| 12:51:24 | 76.9 MB | 1298 MB |
| 12:51:55 | 63.1 MB | 1299 MB |
| 12:52:26 | 56.7 MB | 1300 MB |
| 12:52:57 | 50.9 MB | 1299 MB |

最终编码统计（04:53:17）：

```
submitted=1460 encoded=1460 delivered=1007 queued=0 dropped=0
dropped_keyframes=0 captured_frames=570 in_flight=0 skipped_frames=0
encode_fps=3.79 capture_ms=6.67 convert_ms=4.70 send_ms=7.58
```

agent 内存持续回落，`in_flight=0`、`dropped=0`，无泄漏、无积压。
静态桌面下 3.8 fps 是「有变化才发帧」的正常表现，不是掉帧。

### 10.5 顺带修复

靶机计划任务 `SmartLinkSpecterS11` 的 XML 原本是 `<Triggers />`，
重启后不会自启。已补 `<LogonTrigger><UserId>WIN2025\Administrator</UserId></LogonTrigger>`。
该任务只用于测试，验收后已删除。

### 10.6 结论

- **S11 靶机侧收口**：WGC 采集 → CPU NV12 → 软件 H.264 → WS → 前端
  硬件解码，端到端通过；RDP 断开/恢复 248 ms 自愈。
- **硬件编码未在靶机验收**：QXL 虚拟显卡没有硬编单元，属环境限制。
  硬编已在本机 RX 580 上用 `mf_encoder_probe` 和实时流日志验收过
  （`hardware=true encoder="AMDh264Encoder"`，`in_flight=0~1`，`dropped=0`）。
- **仍需补的动态长稳**：播放视频 10 分钟、`encode_fps` 接近 30 的测试
  还没有做；靶机是虚拟显卡，做这个测试意义有限，建议放到有 GPU 的机器。