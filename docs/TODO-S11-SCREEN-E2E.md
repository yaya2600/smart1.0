# S11 屏幕流端到端联调：进度与验收清单

> 状态：**代码已完成，编译 / 单测 / release 构建全绿；运行时验收卡在本机 AMD 桌面复制异常，待整机重启后继续（2026-10-23）**
> 关联：`docs/SCREEN-STREAM-PROTOCOL.md` §S11、`docs/ROADMAP-v0.2.md`

---

## 1. 已完成

| 模块 | 文件 | 说明 |
|---|---|---|
| 采集 → 转换 → 编码单步管道 | `agent/specter/src/screen/stream.rs` | `pump()` 每次最多推进一帧，返回可发送的 `ScreenFrame` 列表 |
| 2590 命令与推流节拍 | `agent/specter/src/agent/screen_bridge.rs` | `start` / `stop` 解析、33 ms 切片、连续 30 次失败自动停流 |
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

## 8. AMD 硬件编码：黑名单待解除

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

**仍待办**：

1. 解除 `KNOWN_CRASHING_ENCODER_MARKERS` 对 `AMDh264Encoder` 的整卡封禁。
   建议先在一台干净的 Windows 虚机、换一个驱动版本复测，再改默认策略；
   当前保持「默认软件、`SPECTER_SCREEN_HARDWARE=1` 手动强制」。
2. 动态画面长稳测试：播放视频 10 分钟，验收标准为 `in_flight` 保持个位数、
   内存不涨、`encode_fps` 接近 30。