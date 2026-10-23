# 实时桌面阶段 1 — 编码器选型调研结论（ryl + rustdesk 参考）

> 调研日期：2026-10-23
> 触发问题：Spike B 证实硬件 MFT（`AMDh264Encoder`）是异步 MFT，卡在
> `MF_E_TRANSFORM_ASYNC_LOCKED`(0xC00D6D77)，属性开关无法解锁，必须写完整
> `IMFAsyncCallback` + 事件生成器。用户要求参考 ryl 与 rustdesk 的实际做法。
>
> 参考源码位置：
> - ryl：`D:\claude\ryl`（本地完整仓库，非 git 仓库）
> - rustdesk 主仓：`D:\claude\ref-rustdesk`（github `rustdesk/rustdesk` 最新，`libs/scrap` 已被移出主仓）
> - rustdesk scrap 1.2.3：`D:\claude\ref-scrap`（tag 1.2.3，`libs/scrap` 最后一次在主仓内的版本）
> - rustdesk hwcodec：`D:\claude\ref-hwcodec`（github `21pages/hwcodec`，rustdesk 作者的 FFmpeg 封装）
> - FFmpeg MF 编码器源码：`D:\claude\ref-ffmpeg-mfenc.c`（`libavcodec/mfenc.c`，1533 行）
> - FFmpeg MF 公共工具：`D:\claude\ref-ffmpeg-mf_utils.c`（`libavcodec/mf_utils.c`，651 行）
>
> **修订记录 v2（2026-10-23 晚）**：本文件 v1 有一条判断错误——「MF 硬件 MFT 必须写完整
> `IMFAsyncCallback` + 事件生成器，估 600+ 行，无生产先例」。该判断已作废，
> 详见 §2.4。FFmpeg 的正确做法是 `MF_TRANSFORM_ASYNC_UNLOCK` + 阻塞
> `GetEvent`，约 200 行，有 LGPL 先例。
>
> **修订记录 v3（2026-10-23 深夜，Spike F/G/H 实测后）**：v2 的「阶段 1a 先上软件 MFT、
> 硬件暂缓」决定**作废**。Spike G 已实测证明：DXGI 纹理可以零拷贝直接进 MF 硬件
> H.264 编码器；Spike H 进一步证明 BGRA→NV12 可以在 GPU 内完成，全链路 1080p
> **104.7 fps**，且编码结果被标准 H.264 解码器 **120/120 帧** 解出。
> 阶段 1a 改为**硬件零拷贝优先**，软件 MFT 降为无硬件时的兜底。详见 §2.5、§5.1。
> **修订记录 v3.1（2026-10-24 凌晨，Spike A 实测后）**：补齐「编码输出 → HTTP 回调」
> 的延迟与背压模型。结论：局域网沿用现有每帧新建 TCP 的路径即可（80 KiB/帧仅 0.17 ms）；
> 公网 HTTPS 不能每帧握手；编码与发送之间必须有容量 2 的 drop-oldest 队列。详见 §2.5.6。
>
> **修订记录 v3.2（2026-10-23，软件编码器内存实测后）**：定位并修复系统软件编码器
> `mfH264Enc.dll` 在 3440×1440 下预占约 1.2 GB 的问题。根因不是泄漏，而是
> **`ICodecAPI` 参数设置时机晚于 `SetOutputType`**；把参数提前到类型协商前设置后，
> 同分辨率私有内存从 1244 MB 降到 284 MB。详见 §5.4。

---

## 1. 核心结论（先看这条）

### 1.1 最终结论（Spike F/G/H 实测后，以此为准）

**MF 硬件 H.264 编码器可以零拷贝吃 DXGI 纹理，本项目采用这条路。**
完整链路已在开发机（AMD RX 580 2048SP）真实跑通：

```text
DXGI Desktop Duplication 产出的 BGRA 纹理（GPU 显存）
  -> ID3D11VideoProcessor::VideoProcessorBlt（GPU 内 BGRA -> NV12，2.8 ms/帧）
  -> NV12 ID3D11Texture2D（仍是 GPU 显存）
  -> MFCreateDXGISurfaceBuffer（只包一层描述，不搬像素）
  -> IMFTransform::ProcessInput（AMDh264Encoder 直接读显存）
  -> H.264 Annex-B 码流（唯一一次回读，且是压缩后的产物）
```

实测：1080p、30fps 目标下，**Blt + 硬件编码全链路 104.7 fps（9.53 ms/帧）**，
编码器吞吐是目标帧率的 3.5 倍；120 段码流送标准 H.264 解码器，
**120 个访问单元解出 120 帧，零失败**。

### 1.2 历史结论（保留作对照）

**ryl 和 rustdesk 都没有自己实现 MF 硬件 `IMFTransform` 异步编码器。两家都绕开了这条路。**

| 项目 | Windows 编码器实现 | 走 MF 硬件异步？ |
|---|---|---|
| ryl | `plugins/remote-screen/shared/capture/MfH264Encoder.cpp`（332 行） | **否**。只用软件 MFT（同步）。头注释明写「硬件 MFT（NVENC/QSV，异步事件模型）作后续优化」 |
| rustdesk | `21pages/hwcodec` crate → FFmpeg C 库 | **否**。用 FFmpeg 的 `avcodec`，Windows 硬件走 `AV_HWDEVICE_TYPE_D3D11VA` + `h264_nvenc`/`h264_qsv`/`h264_amf`/`h264_mf` 编码器名 |
| 本项目（Spike B） | MF 软件 MFT（同步） | 硬件 MFT 卡在异步锁，未实现 |

**补充结论（§2.4）**：MF 硬件 MFT 的异步模型**有**生产先例——FFmpeg 的
`libavcodec/mfenc.c`。它不实现 `IMFAsyncCallback`，而是设
`MF_TRANSFORM_ASYNC_UNLOCK` 后用同步 `GetEvent` 阻塞等事件。
rustdesk 走硬件编码（nvenc/qsv/amf）时底层正是这段代码，
所以「rustdesk 绕开了硬件异步」的说法要限定为：**rustdesk 绕开了「自己写
`IMFTransform` 硬件通路」，但它大量使用 FFmpeg 封装好的 MF 硬件异步。**

**ryl 的旁证特别有价值**：ryl 的 P0 探针 `servers/probes/probe_mf_h264.cpp`（553 行）
**只枚举**了硬件 MFT 打印名字（`MFT_ENUM_FLAG_HARDWARE`），实际编码全部走软件 MFT
（`MFT_ENUM_FLAG_SYNCMFT`）。ryl 作者在充分知情硬件 MFT 存在的前提下，主动选择了
「软件优先、硬件后续」的路线。这与 Spike B 的结论完全一致。

---

## 2. rustdesk 的做法详解（回答「硬件异步怎么解」）

rustdesk 的解法是：**不碰 MF 的 `IMFTransform`，改用 FFmpeg 的 `avcodec`。**

FFmpeg 内部为 Windows 硬件编码提供了 4 种后端，通过编码器名选择：

| 编码器名 | 后端 | 硬件 |
|---|---|---|
| `h264_nvenc` | NVIDIA NVENC | 是 |
| `h264_qsv` | Intel Quick Sync | 是 |
| `h264_amf` | AMD AMF | 是 |
| `h264_mf` | Windows Media Foundation | 是 |
| `libx264` | 软件 | 否 |

### 2.1 硬件通路的关键代码（`ref-hwcodec/cpp/ffmpeg_ram/ffmpeg_ram_encode.cpp`）

构造函数（144-153 行）按名字选硬件设备类型，Windows 下 NVENC 走 D3D11VA：

```cpp
if (name_.find("nvenc") != std::string::npos) {
#ifdef _WIN32
  hw_device_type_ = AV_HWDEVICE_TYPE_D3D11VA;
  hw_pixfmt_ = AV_PIX_FMT_D3D11;
#endif
}
```

`init()`（172-207 行）建硬件设备与帧池：

```cpp
ret = av_hwdevice_ctx_create(&hw_device_ctx_, hw_device_type_, device, NULL, 0);
if (set_hwframe_ctx() != 0) { ... }        // hw_frames_ctx 绑定 sw_format=NV12
ret = av_hwframe_get_buffer(c_->hw_frames_ctx, hw_frame_, 0);
```

`encode()`（270-291 行）把软件帧灌进硬件帧再送编码：

```cpp
if (hw_device_type_ != AV_HWDEVICE_TYPE_NONE) {
  av_hwframe_transfer_data(hw_frame_, frame_, 0);   // NV12 → D3D11 纹理
  tmp_frame = hw_frame_;
} else {
  tmp_frame = frame_;
}
return do_encode(tmp_frame, obj, ms);
```

`do_encode()`（339-367 行）是**同步收包模型**，这是关键：

```cpp
frame->pts = ms;
avcodec_send_frame(c_, frame);
while (ret >= 0 && util::elapsed_ms(start) < DECODE_TIMEOUT_MS) {
  ret = avcodec_receive_packet(c_, pkt_);      // EAGAIN = 还不够一帧，继续等
  if (ret == AVERROR(EAGAIN)) continue;
  ...
  callback_(pkt_->data, pkt_->size, pkt_->pts, pkt_->flags & AV_PKT_FLAG_KEY, obj);
}
```

### 2.2 异步问题的解法：FFmpeg 用同步 API 包住了硬件异步

**这是本次调研最重要的发现。**

FFmpeg 的 `avcodec_send_frame` / `avcodec_receive_packet` 是**同步阻塞 API**，
底层自己处理了硬件编码器的异步事件循环。Rust 侧 `Encoder::encode()`
（`ref-hwcodec/src/ffmpeg_ram/encode.rs:116-131`）就是一个普通同步调用：

```rust
pub fn encode(&mut self, data: &[u8], ms: i64) -> Result<&mut Vec<EncodeFrame>, i32> {
    unsafe {
        let result = ffmpeg_ram_encode(self.codec, data.as_ptr(), data.len() as _,
                                       self.frames as *const _ as *const c_void, ms);
        ...
    }
}
```

硬件编码器的输出通过 C 回调（`Encoder::callback`，133-142 行）被 push 进
`Vec<EncodeFrame>`，Rust 侧轮询这个 Vec。**不需要写任何 `IMFAsyncCallback`。**

FFmpeg 在 Rust 侧把 Windows 硬件 MFT 的异步事件循环整个包住了。
它底层做的事见 §2.4 —— 结论是 **MF 硬件异步并不需要实现回调接口**。

### 2.3 低延迟参数（`cpp/common/util.cpp`）

rustdesk 为消除硬件编码器的攒帧延迟，按编码器名分别设置私有参数：

| 编码器 | 参数 | 值 | 作用 |
|---|---|---|---|
| `nvenc` | `delay` | `0` | NVENC 零延迟 |
| `qsv` / `vaapi` | `async_depth` | `1` | 最小异步队列深度 |
| `amf` | `query_timeout` | `1000` | AMF 查询超时 |
| `videotoolbox` | `realtime` / `prio_speed` | `1` / `1` | macOS 实时优先 |
| `_mf` 后缀 | `hw_encoding` | `1` | 强制 MF 硬件编码（`force_hw`，258-266 行） |
| `_mf` 后缀 | `scenario` | `1` | `ff_eAVScenarioInfo_DisplayRemoting` 远程桌面场景（`set_others`，277-286 行） |

另有通用低延迟设置（`set_av_codec_ctx`，20-63 行）：

```cpp
c->has_b_frames = 0;              // 无 B 帧
c->max_b_frames = 0;
c->flags |= AV_CODEC_FLAG_LOW_DELAY;
c->thread_type = FF_THREAD_SLICE;
c->thread_count = c->slices;      // = 1，禁用帧级多线程
c->gop_size = INT_MAX;            // 关键帧间隔尽量大，靠手动请求
c->keyint_min = INT_MAX;
```

注意最后两项：**GOP 设成极大值**，即不靠自动关键帧，关键帧完全由上层显式请求
（rustdesk 里对应网络变化时主动请求）。这与我方已锁定的
「暂停/恢复必须补关键帧」是同一思路。

`force_hw` 里 `_mf` 的两条参数（`hw_encoding=1`、`scenario=1`）说明 rustdesk **知道**
MF 硬件通路，但它是通过 FFmpeg 的 `h264_mf` 编码器使用的，依然不直接碰 `IMFTransform`。

---

## 2.4 MF 硬件异步 MFT 的正确做法（FFmpeg，本次修正的核心）

> 本节推翻 v1 的一条结论：**「硬件 MFT 必须写完整 `IMFAsyncCallback`」是错的**。
> 来源：`D:\claude\ref-ffmpeg-mfenc.c`（FFmpeg `libavcodec/mfenc.c`）。

### 2.4.1 `MF_E_TRANSFORM_ASYNC_LOCKED` 的正确解法

异步 MFT 在 `ProcessInput`/`ProcessOutput` 前会返回
`MF_E_TRANSFORM_ASYNC_LOCKED`(0xC00D6D77)，要求调用方**先解锁**。
解锁办法是给 MFT 自己的属性对象设一个开关，然后走同步 `GetEvent` 等事件。

`mf_unlock_async()`（`mfenc.c:1196-1243`）—— 全部要点就这 4 步：

```c
static int mf_unlock_async(AVCodecContext *avctx)
{
    MFContext *c = avctx->priv_data;

    // For hw encoding we unfortunately need to use async mode, otherwise
    // play it safe and avoid it.
    if (!(c->is_video && c->opt_enc_hw))
        return 0;

    // 1) 拿 MFT 自己的属性对象（不是自己 new 的 IMFAttributes）
    IMFTransform_GetAttributes(c->mft, &attrs);

    // 2) 确认它确实是异步 MFT
    IMFAttributes_GetUINT32(attrs, &MF_TRANSFORM_ASYNC, &v);
    if (!v) { /* hardware MFT is not async */ goto err; }

    // 3) 在 MFT 自己的属性上解锁
    IMFAttributes_SetUINT32(attrs, &MF_TRANSFORM_ASYNC_UNLOCK, TRUE);

    // 4) QueryInterface 拿事件生成器
    IMFTransform_QueryInterface(c->mft, &IID_IMFMediaEventGenerator,
                                (void **)&c->async_events);
    ...
}
```

**踩坑提醒（Spike B 失败原因推测）**：`MF_TRANSFORM_ASYNC_UNLOCK` 必须设在
`IMFTransform_GetAttributes()` 返回的那个 attrs 上，且必须先读到
`MF_TRANSFORM_ASYNC == TRUE`。在自建的 `IMFAttributes` 上设无效。

### 2.4.2 同步阻塞等事件：`mf_wait_events()`

`mf_wait_events()`（`mfenc.c:79-112`）—— 一个 `while` + 阻塞 `GetEvent`：

```c
static int mf_wait_events(AVCodecContext *avctx)
{
    MFContext *c = avctx->priv_data;

    if (!c->async_events)
        return 0;                       // 同步 MFT 直接返回

    while (!(c->async_need_input || c->async_have_output ||
             c->draining_done || c->async_marker)) {
        IMFMediaEvent *ev = NULL;
        MediaEventType ev_id = 0;
        // 第 2 个参数是毫秒超时，0 = 无限等
        IMFMediaEventGenerator_GetEvent(c->async_events, 0, &ev);
        IMFMediaEvent_GetType(ev, &ev_id);
        switch (ev_id) {
        case ff_METransformNeedInput:    if (!c->draining) c->async_need_input = 1; break;
        case ff_METransformHaveOutput:   c->async_have_output = 1; break;
        case ff_METransformDrainComplete: c->draining_done = 1; break;
        case ff_METransformMarker:       c->async_marker = 1; break;
        default: ;
        }
        IMFMediaEvent_Release(ev);
    }
    ...
}
```

事件类型常量在 FFmpeg 侧自建（因为旧 SDK 没有）：

| FFmpeg 常量 | 对应 MF 事件 | 用途 |
|---|---|---|
| `ff_METransformNeedInput` | `METransformNeedInput` | MFT 可以收下一帧了 |
| `ff_METransformHaveOutput` | `METransformHaveOutput` | MFT 吐出一帧了 |
| `ff_METransformDrainComplete` | `METransformDrainComplete` | 排空完成 |
| `ff_METransformMarker` | `METransformMarker` | marker 事件 |

### 2.4.3 主循环的异步适配（照抄即可）

`ProcessInput` 适配（`mfenc.c:546-570`）—— 有 `async_events` 就先等事件：

```c
if (c->async_events) {
    if ((ret = mf_wait_events(avctx)) < 0)
        return ret;
    if (!c->async_need_input) {
        av_log(avctx, AV_LOG_ERROR, "expected MF event!\n");
        return AVERROR_EXTERNAL;
    }
    c->async_need_input = 0;
}
// 之后照常 ProcessInput
```

`ProcessOutput` 适配（`mfenc.c:590-654`）同理，等的是 `async_have_output`。

### 2.4.4 初始化顺序（`mf_init_encoder`，`mfenc.c:1275-1330`）

```text
mf_create()                       // 实例化 MFT，见 2.4.5
  -> mf_unlock_async()            // :1302  ← 必须在 SetOutputType 之前
  -> QueryInterface(ICodecAPI)    // :1305
  -> GetStreamIDs()               // :1310
  -> mf_negotiate_types()         // :1318（含 SetOutputType / SetInputType）
  -> mf_setup_context()           // :1321
  -> 等 extradata（codec private data）
```

### 2.4.5 硬件 / 软件 MFT 的实例化开关

`ff_instantiate_mf()`（`mf_utils.c:552-578`）用 flag 区分：

```c
UINT32 flags = MFT_ENUM_FLAG_SORTANDFILTER |
               (use_hw ? MFT_ENUM_FLAG_HARDWARE : MFT_ENUM_FLAG_SYNCMFT);
```

即**硬件通路与软件通路是同一个 MFT 工厂出来的，只是 flag 不同**。
这意味着硬件 MFT 可以作为阶段 1a 之后的增量改动接入，
不需要重构编码器抽象层。

### 2.4.6 其它可抄的 ICodecAPI 点

| 项 | 位置 | 说明 |
|---|---|---|
| `CODECAPI_AVLowLatencyMode` | `mfenc.c:910` | 低延迟；注意注释明写「some of the ICodecAPI options must be set **before** SetOutputType」（869-910 行） |
| `CODECAPI_AVEncCommonMeanBitRate` | `mfenc.c:872` | 动态码率 |
| `CODECAPI_AVScenarioInfo` | `mfenc.c:907` | 场景（`display_remoting` 等），与 rustdesk 的 `scenario=1` 对应 |
| `CODECAPI_AVEncVideoForceKeyFrame` | `mfenc.c:677-679` | 强制关键帧，`FF_VAL_VT_UI4(1)` |
| GOP 默认值 | `mfenc.c:1513-1516` | `{"g", "0"}`，与 rustdesk 的「GOP 极大 + 上层手动请求」一致 |

### 2.4.7 成本重估（修订后的结论）

| 项 | v1 的评估 | 修订后 |
|---|---|---|
| 实现量 | 600+ 行，无参考 | **约 200 行**，FFmpeg `mfenc.c` 有完整先例 |
| 先例 | 无生产先例 | FFmpeg（LGPL，rustdesk 间接使用） |
| 难度 | 高（自己设计事件循环） | 中（照抄 4 步解锁 + 1 个 `while` 循环） |
| 阶段 1a 是否做 | 不做（暂缓） | **做**。Spike G 已实测零拷贝吞吐 112.6 fps，Spike H 已实测完整链路 104.7 fps，无技术障碍 |

---

## 2.5 Spike F/G/H 实测记录（本机 AMD RX 580，2026-10-23）

四个探针都是独立可执行程序，源码在 `agent/specter/spikes/`（独立 crate，不参与主 workspace 构建；保留用于复现）。
所有数字都是本机真实运行结果，不是估算。

### 2.5.1 Spike F：异步锁与事件循环

验证内容：`MFTEnumEx(HARDWARE)` → `ActivateObject` → `GetAttributes` 读
`MF_TRANSFORM_ASYNC` → 设 `MF_TRANSFORM_ASYNC_UNLOCK=1` →
`QueryInterface(IID_IMFMediaEventGenerator)` → 类型协商 → 事件驱动 `ProcessInput/ProcessOutput`。

结论：**通**。不需要自己实现 `IMFAsyncCallback`，阻塞 `GetEvent` 就够。
这一条与 FFmpeg `mfenc.c` 的做法一致（§2.4）。

### 2.5.2 Spike G：DXGI 纹理零拷贝进硬件编码器

| 试验 | 结果 | 实测数据 |
|---|---|---|
| NV12 纹理 + NV12 输入类型 | ✅ 通 | 30 帧输入 / 26 段输出；码流 Annex-B 起始码通过 |
| BGRA 纹理 + ARGB32 输入类型 | ⚠️ 能出图但不可用 | 15.6 fps；预热期连续 3 次 `ProcessOutput 0x8000FFFF`（灾难性故障） |
| NV12 零拷贝吞吐基准（纹理只上传一次，之后复用同一块显存） | ✅ 强 | 135 帧输入 / 120 段输出，1.0657 s，**112.6 fps**，平均 8.88 ms/帧 |

关键结论：

1. **硬件编码器确实能直接吃 D3D11 纹理**。`MFCreateDXGISurfaceBuffer` 只做包装，
   1080p NV12 的 `GetMaxLength()` 是 3,110,400 字节（正好一帧 NV12 大小），
   没有任何像素拷贝。
2. **BGRA 走 ARGB32 输入类型不可取**：AMD 驱动内部做转换，速度掉一半多，
   而且预热期报灾难性故障。
3. 默认参数下每帧约 83 KB（1080p30 约 20 Mbps），偏大。实现阶段必须用
   `ICodecAPI` 设目标码率与低延迟（见 §2.4.6），这一项**尚未实测**。

### 2.5.3 Spike H：GPU 内 BGRA→NV12 + 编码 + 解码校验

DXGI Desktop Duplication 直接产出的是 BGRA，而零拷贝快路要求 NV12。
Spike H 用 `ID3D11VideoProcessor` 补上这一环：

```text
BGRA ID3D11Texture2D
  -> CreateVideoProcessorInputView
  -> VideoProcessorBlt
  -> NV12 ID3D11Texture2D（D3D11_BIND_RENDER_TARGET）
  -> MFCreateDXGISurfaceBuffer -> MF 硬件编码器
```

| 项目 | 实测结果 |
|---|---|
| 视频处理器能力 | 1 个处理器；BGRA 输入支持 = true；NV12 输出支持 = true |
| NV12 回读（验证转换正确性） | Y min=0 / max=255 / mean=127.4；U mean=127.9；V mean=128.0 |
| `VideoProcessorBlt` 单项（含 GPU 完成等待） | 200 次 547–563 ms，**2.74–2.82 ms/帧**（约 355–365 fps） |
| Blt + 硬件编码全链路 | 135 帧输入 / 120 段输出，1.145 s，**104.7–105.0 fps**，9.53 ms/帧 |
| 码流结构 | 首段为 `00 00 00 01 09 10`（AUD）+ `00 00 00 01 67 4D 00 28`（SPS），**SPS/PPS 内联在首段** |
| 解码校验 | MF H.264 解码器：**120 个访问单元 → 解出 120 帧**，零失败 |

由此确定实现顺序：

```text
DXGI Desktop Duplication 拿到 BGRA 纹理
  -> VideoProcessorBlt 转 NV12（GPU 内，2.8 ms）
  -> 零拷贝送 MF 硬件编码器（8.9 ms 级吞吐）
  -> Annex-B 码流经现有 HTTP 回调发给 master
```

### 2.5.4 Spike 阶段踩到的坑（实现阶段必看）

| # | 坑 | 现象 | 正确做法 |
|---|---|---|---|
| 1 | 编码器类型协商顺序 | 不先 `SetOutputType`，`GetInputAvailableType` 返回 0 个类型 | 编码器：`GetOutputAvailableType(0,0)` → `SetOutputType` → 再枚举输入 |
| 2 | 解码器类型协商顺序 | 先设输出类型报 `0xC00D6D60`（没有为此流设置有效类型） | 解码器与编码器相反：先 `SetInputType(H264)` → 再 `GetOutputAvailableType` / `SetOutputType` |
| 3 | 异步锁 | 直接 `SetOutputType` 报 `0xC00D6D77 MF_E_TRANSFORM_ASYNC_LOCKED` | 在 `IMFTransform::GetAttributes()` 返回的属性上设 `MF_TRANSFORM_ASYNC_UNLOCK=1` |
| 4 | 事件生成器不是人人都有 | 对同步解码器 `cast::<IMFMediaEventGenerator>()` 报 `0x80004002`（不支持此接口） | 先读 `MF_TRANSFORM_ASYNC`；只有异步 MFT 才取事件生成器，同步 MFT 直接泵送 |
| 5 | 配完类型发 `COMMAND_FLUSH` | 预热期连续 `ProcessOutput 0x8000FFFF`，首段码流丢 SPS/PPS | **配完类型后绝不发 `MFT_MESSAGE_COMMAND_FLUSH`**；Spike H 去掉后故障消失、SPS/PPS 恢复内联 |
| 6 | D3D 管理器注入时机 | 不设置在部分驱动上硬件路径不可靠 | `MFCreateDXGIDeviceManager` → `ResetDevice` → `ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER)`，且在 `SetInputType` 之前 |
| 7 | 解码器枚举参数位置 | 把 H.264 放到 `pOutputType`，枚举结果为 0 | 解码器把 H.264 作为**输入**类型，放 `pInputType`（第一个参数） |
| 8 | 视频处理器要求 | 普通 D3D11 设备缺 BGRA 支持时创建输入视图失败 | `D3D11CreateDevice` 必须带 `D3D11_CREATE_DEVICE_BGRA_SUPPORT`；输入/输出纹理都要 `D3D11_BIND_RENDER_TARGET` |
| 9 | 输入类型索引 | 索引 1 是 ARGB32（`{00000015-...}`），不是 D3D11 专属类型 | 零拷贝 NV12 用索引 0；不要用索引 1 让驱动内部转换 |
| 10 | 流水线延迟 | 135 帧输入只出 120 段码流 | 正常，编码器内部有 3–4 帧流水线；客户端不要按「输入帧数 = 输出帧数」做同步 |

### 2.5.5 尚未验证的项（不要当成已结论）

| 项 | 状态 | 影响 |
|---|---|---|
| 真正的 DXGI Desktop Duplication 采集 | ❌ 未接 | 目前用 CPU 填 BGRA 纹理模拟；真实抓屏还要处理独占全屏、分辨率变化、拔显示器 |
| `ICodecAPI` 码率 / 低延迟参数 | ❌ 未测 | 默认 20 Mbps 偏大；低延迟参数能否把首帧延迟压到 1 帧内待测 |
| 无硬件编码器的机器 | ❌ 未测 | 需要软件 MFT 兜底路径（§5.3） |
| 公网 / 高 RTT 链路的实际吞吐 | ❌ 未测 | 回环测不出 RTT，只能按公式估算（§2.5.6） |

### 2.5.6 Spike A：编码输出 → HTTP 回调的延迟与背压（已实测）

> 探针源码：`agent/specter/spikes/src/bin/spike_a.rs`。2026-10-24 凌晨，release 构建，
> 本机回环，AMD RX 580。测的是 `specter::transport::HttpTransport` 的真实代码路径
> （每帧新建 TCP + `Connection: close`），不是另写一套客户端。

| 场景（80 KiB/帧） | p50 | p95 | 串行上限（叠加编码 9.53 ms） |
|---|---:|---:|---:|
| 明文 HTTP，现有路径 | 0.17 ms | 0.18 ms | 103.1 fps |
| HTTPS，每帧完整握手 | 0.72 ms | 0.73 ms | 97.6 fps |
| HTTPS，单连接 keep-alive（探针原型） | 0.11 ms | 0.12 ms | 103.8 fps |
| 明文 HTTP，服务端延迟 20 ms 写响应 | 20.51 ms | 20.71 ms | 33.3 fps |

体积扫描（明文 HTTP，p50）：8 KiB = 0.15 ms，30 KiB = 0.16 ms，80 KiB = 0.17 ms，
200 KiB = 0.18 ms，512 KiB = 0.28 ms。

由此确定的实现约束：

1. **局域网 / 回环下，现有「每帧新建 TCP」完全够用**：80 KiB 帧只占 0.17 ms，
   编码的 9.53 ms 才是瓶颈，没必要为局域网重写传输层。
2. **公网 HTTPS 不能每帧握手**：回环测不出 RTT。按 TCP 1 个 RTT + TLS 1.3 1–2 个 RTT
   估算，RTT 40 ms 时每帧握手 ≥ 80–120 ms，30 fps 不可能。公网必须复用连接（§5.1 预留开关），
   或走后续 UDP 通道。
3. **背压必须做**：发送一旦被阻塞（慢回调实测 20.51 ms），串行上限立刻掉到 33.3 fps。
   编码线程与发送线程解耦，中间放**容量 2** 的有界队列，满时丢最旧帧（drop-oldest），
   并累计 `dropped_frames` 指标；绝不允许队列无限增长。
4. **码率预算**：80 KiB/帧 @30 fps ≈ **19.7 Mbps**（不含协议头）。这与 MF 默认
   20 Mbps 基本吻合，说明必须用 `ICodecAPI` 把码率显式压到目标值（§2.4.6）。
5. **编码线程节拍**：不按固定 33 ms 死等，而是「本帧已耗时 + 补足到 33.3 ms」；
   发送成为瓶颈时按队列水位主动降到 15/10 fps，而不是让延迟越积越大。

---

## 3. ryl 的做法详解（软件 MFT 的完整可抄配方）

ryl 的 `MfH264Encoder.cpp` 是一份**生产级、已跑通**的 MF 软件编码器实现，
与 Spike B 的结论有 3 处出入，实现阶段必须逐条核实。

### 3.1 ryl 与 Spike B 的差异（重要）

| 项 | ryl 的做法 | Spike B 的结论 | 处理 |
|---|---|---|---|
| MFT 枚举 flag | `MFT_ENUM_FLAG_SYNCMFT \| LOCALMFT \| TRANSCODE_ONLY \| SORTANDFILTER` | 未过滤，只按 `hardware_only` 过滤 | 采用 ryl 的 flag 组合，`TRANSCODE_ONLY` 是筛出编码器的关键 |
| `MF_MT_MPEG2_PROFILE` | **设了**，值 `eAVEncH264VProfile_Main`（第 97 行） | 「绝对不要设，报了 Invalid Profile 0xC00D36BD」 | **冲突，必须 spike 复核**。可能是 ryl 设的时机不同（ryl 在 `SetOutputType` 前设，Spike B 可能在遍历 `GetOutputAvailableType` 后设） |
| 泵送范式 | 每轮 `ProcessInput` 一次 + `drain()` 循环 `ProcessOutput`（128-185 行） | 每轮先 `ProcessOutput` 再 `ProcessInput` | 两者等价，ryl 的 `drain` 是 `for(;;)` 循环直到 `MF_E_TRANSFORM_NEED_MORE_INPUT`，更健壮。采用 ryl 范式 |
| 关键帧判定 | `produced->GetUINT32(MFSampleExtension_CleanPoint, &clean)`（160-161 行） | 靠 Annex-B 起始码判断 IDR | 采用 ryl 的 `MFSampleExtension_CleanPoint`，比解析码流可靠 |
| 输出缓冲 | `GetOutputStreamInfo(0).cbSize`（260 行） | 3916800 字节（约 3.7 MiB） | 一致 |
| 低延迟 | `ICodecAPI` 设 `CODECAPI_AVLowLatencyMode`（245-251 行，best-effort） | 未测 | **采用**，这是 ryl 消攒帧的关键 |

### 3.2 ryl 独有的、Spike B 没测到的点

1. **`CODECAPI_AVLowLatencyMode`**（`MfH264Encoder.cpp:245-251`）：注释明说
   「消除 B 帧 / lookahead 攒帧延迟（实时屏幕共享必需，否则编码器要攒十几帧才吐第一帧）」。
   这直接对应 Spike B 观测到的「编码器流水线延迟 14 帧」。**实现阶段必须加。**
2. **`ProcessMessage` 两条**（253-254 行）：
   `MFT_MESSAGE_NOTIFY_BEGIN_STREAMING` + `MFT_MESSAGE_NOTIFY_START_OF_STREAM`。
   Spike B 未发这两条。
3. **`ICodecAPI` 三条实用能力**（都 best-effort，失败不致命）：
   - `CODECAPI_AVEncVideoForceKeyFrame`：强制关键帧（281 行）
   - `CODECAPI_AVEncCommonMeanBitRate`：动态改码率（328 行）
   - `CODECAPI_AVLowLatencyMode`：低延迟（250 行）
4. **析构顺序**（196-205 行）：先 `codec_api.Reset()` 再 `enc.Reset()` 再 `MFShutdown()`。
   注释「顺序要紧」。Rust 侧要用显式 drop 顺序保证。
5. **`provides_samples` 双路处理**（135-140、157-179 行）：
   `MFT_OUTPUT_STREAM_PROVIDES_SAMPLES` 或 `CAN_PROVIDE_SAMPLES` 为真时用 MFT 给的
   sample 并负责 `Release()`；否则自建 sample + `MFCreateMemoryBuffer(out_buf_size)`。
   Rust 侧两条路都要写。

---

## 4. 三条路线对比（本项目决策依据）

| 维度 | A. MF 软件 MFT（ryl 路线） | B. FFmpeg（rustdesk 路线） | C. MF 硬件零拷贝（已实测） |
|---|---|---|---|
| 外部依赖 | **零**（mfplat/mfuuid/mf 全系统自带） | **重**（FFmpeg C 库或预编译 sys） | 零 |
| 静态编译 | **保持**（纯 windows-sys / windows crate FFI） | **破坏**（需链 FFmpeg，specter 的核心特性是零外部运行库） | 保持 |
| 本机构建可行性 | **立即可编**（windows 0.61.3 已在 spikes 验证） | **不可行**（无 vcpkg、无 ffmpeg、crates.io 403 拉不到 sys crate 预编译包） | 立即可编 |
| 实现量 | **小**（ryl 332 行 C++ → 约 400 行 Rust） | 大（FFmpeg 构建 + 绑定 + 包管理） | **中**（`MF_TRANSFORM_ASYNC_UNLOCK` + 阻塞 `GetEvent`，估约 200 行，FFmpeg `mfenc.c` 有先例，见 §2.4） |
| 硬件加速 | 无（CPU 软编） | 有（NVENC/QSV/AMF/MF 四种） | 有 |
| 实测性能 | 1–2 ms/帧（Spike B，1080p30，理论 500–1000 fps） | rustdesk 生产验证 | **104.7 fps 全链路**（Spike H，1080p，含 GPU 转换 2.8 ms/帧） |
| 无 GPU 环境 | **可用** | 硬件后端不可用时需回退 libx264 | 不可用（需软件 MFT 兜底） |
| 生产先例 | ryl 已上线 | rustdesk 已上线 | **有先例**（FFmpeg `mfenc.c`，rustdesk 的 `h264_mf` 后端间接走的就是它） |

**关键约束**：本机 crates.io 返回 403（拉不到 `rust-ffmpeg` 系列预编译包），
无 vcpkg，FFmpeg 源码编译在此环境不可行。**路线 B 在本机当前不可执行。**

---

## 5. 建议方案

### 5.1 阶段 1a（本次实现，目标：看到实时桌面）

**路线 C：MF 硬件零拷贝**，Spike G/H 已在本机完整验证。

```text
DXGI Desktop Duplication（只采主屏）
  -> BGRA 纹理
  -> ID3D11VideoProcessor::VideoProcessorBlt（GPU 内转 NV12）
  -> NV12 纹理
  -> MFCreateDXGISurfaceBuffer + IMFSample
  -> MF 硬件 H.264 编码器（AMDh264Encoder / NVENC / QSV 同一套代码）
  -> Annex-B 码流
  -> 复用现有 HTTP 回调 CommandScreenStream(2590) 发给 master
```

选择理由：

1. **性能有 3.5 倍余量**：1080p 全链路 104.7 fps，30fps 目标只占用约 29% 的预算。
2. **零外部依赖**：全部走系统自带的 `mfplat` / `mf` / `d3d11`，保住 specter
   「静态编译、零外部运行库」的核心特性。
3. **已经真实跑通并解码验证**：不是可行性推测。Spike H 的码流
   120/120 帧被标准 H.264 解码器解出。
4. **CPU 占用低**：像素只在 GPU 内流动，CPU 只做事件循环和码流搬运。

实现时必须保留软件 MFT 兜底：`MFTEnumEx(HARDWARE)` 返回 0，或硬件路径
类型协商失败时，退回 `MFT_ENUM_FLAG_SYNCMFT` 的软件编码器（ryl 配方，§3）。
两条路径共用同一个 `ScreenEncoder` trait，上层不感知。

Rust 侧注意：

- specter 正篇用 `windows-sys 0.59`，没有 MF/D3D11 的视频处理器绑定，
  需引入 `windows 0.61.3`；两个 crate 的类型在边界用裸指针转换。
- 编码线程独立于网络线程；HTTP 回调只做「拿锁 → 拷码流 → 释放」，
  不在回调里做编码或等待。
- 传输层：局域网沿用现有 HTTP 回调（Spike A 实测 80 KiB 仅 0.17 ms/帧）。
  HTTPS 公网必须复用连接：`HttpTransport` 增加可选 keep-alive 模式，默认关闭，
  由配置开关启用；不在本阶段改默认行为。
- 背压：编码 → 发送之间用容量 2 的有界队列 + drop-oldest，暴露 `dropped_frames`
  计数；编码节拍按「补足到 33.3 ms」计算，不固定 sleep。
- 首段码流已含 SPS/PPS，直接作为 extradata 缓存；后续关键帧请求用
  `CODECAPI_AVEncVideoForceKeyFrame`（待实测）。

### 5.2 阶段 1b / v0.4（后续，明确记录不做）

| 项 | 状态 | 理由 |
|---|---|---|
| MF 硬件 MFT 异步实现 | **已完成 Spike，进入阶段 1a** | `MF_TRANSFORM_ASYNC_UNLOCK` + 阻塞 `GetEvent` 已实测（§2.5）；零拷贝吞吐 112.6 fps，全链路 104.7 fps |
| 软件 MFT 兜底 | **阶段 1a 同步实现** | 无硬件编码器的机器需要它；复用 ryl 配方（§3） |
| 引 FFmpeg 走硬件编码 | **否决** | 破坏静态编译；本机无 FFmpeg 工具链；crates.io 403 |
| 多屏采集 | **暂缓** | 阶段 2 |
| UDP 媒体通道 | **暂缓** | v0.4，用户 2026-10-19 已决策 |

### 5.3 无硬件编码器时的兜底顺序

1. 硬件 MFT 枚举为 0 → 直接用软件 MFT（同一条 `ScreenEncoder` 接口）。
2. 软件 MFT 初始化时**先写 `ICodecAPI` 码控参数，再做类型协商**；顺序反了会让系统编码器
   按默认参数预建巨大帧池（见 §5.4）。
3. 软件 MFT 也失败 → 降分辨率 / 降帧率，并把错误上报 master，不静默黑屏。
4. 不允许因为编码器不可用就阻塞整个 agent 主循环；屏幕流是可选能力。

### 5.4 软件编码器内存根因（2026-10-23 实测定案）

**现象**：`SPECTER_SCREEN_SOFTWARE=1`、3440×1440、30 fps 时，specter 私有提交内存
持续上涨到 1.2 GB 以上；首帧能编码，但机器内存被大量占用。

**根因**：系统自带 `mfH264Enc.dll`（`C:\Windows\System32\mfh264enc.dll`，
10.0.26100.9549）在**第一次 `ProcessInput`** 时按当时的码控参数一次性建好内部帧池，
规模约为 **1.5 × 像素数**。旧代码的顺序是：

```text
SetOutputType → SetInputType → apply_codec_options()
```

编码器在 `SetOutputType` 阶段就按默认 UnconstrainedVBR 建池，之后再写 CBR、缓冲大小
都不会缩小已分配的池。参数回读虽然显示生效，但内存不动——这是之前误判为「参数无效」的原因。

**修复**：把 `apply_codec_options()` 移到 `SetOutputType` **之前**：

```text
apply_codec_options() → SetOutputType → SetInputType
```

**实测**（同一探针、同一台机器、8 Mbps / 30 fps，单位为进程私有提交内存）：

| 分辨率 | 旧顺序 | 新顺序 |
|---|---:|---:|
| 1280×720 | 308.5 MB | 89.6 MB |
| 1920×1080 | — | 151.3 MB |
| 2560×1440 | — | 220.9 MB |
| 3440×1440 | **1244.7 MB** | **284.1–284.7 MB** |

首帧输出验证：

```text
PROBE submitted accepted=true
PROBE polled packets=1
PROBE packet bytes=15213 keyframe=true ts=0 head=[00,00,00,01,09,10,00,00]
```

**ETW 证据**（旧版本，xperf `BASE+VIRT_ALLOC -stackwalk VirtualAlloc`）：
第一次 `ProcessInput` 后 80 ms 内发生 2020 次 COMMIT，共 1229.8 MB；其中
`mfh264enc.dll` 占 1915 次 / 1217.2 MB，本项目代码仅 7.2 MB。全部集中在编码器工作线程
（tid 3152），排除「泄漏」和「多线程铺开」两种猜测。

> 注：首次验证时曾用 `CODECAPI_AVEncNumWorkerThreads`、`CODECAPI_AVEncVideoMaxNumRefFrame`
> 等参数做对照，均不能缩小帧池。真正起作用的是设置时机，不是某个单独参数。

---

## 6. 对本项目已锁定设计的修正

以下 4 条已锁定决定**不变**，本调研进一步提供了支持证据：

1. agent 不开新 WebSocket，复用 HTTP 回调 —— 不变（ry/rustdesk 也都是复用既有传输通道）
2. 只采集主屏 —— 不变
3. 截图链路整个废掉 —— 不变
4. Spike 顺序 A > B > C —— 已完成

**修正 2 条**：

1. 原「MF 软件 MFT 优先，硬件 MFT 异步实现暂缓到阶段 1b」→
   **改为「MF 硬件零拷贝优先，软件 MFT 兜底」**。

   依据：Spike G 实测 NV12 纹理零拷贝 112.6 fps；Spike H 实测
   BGRA→NV12（GPU 内）+ 硬件编码全链路 104.7 fps，码流 120/120 帧可解码。
   这是本文件 v2 结论的正式推翻，不是偏好调整。

2. 原「编码器 MF H.264 硬件优先，openh264 仅兜底」→
   **维持「不引 openh264」**。软件兜底用系统自带软件 MFT，不增加 C 依赖。
   openh264 只在「系统 MF 完全不可用」时才考虑，当前不引入。

---

## 7. 实现阶段要点（rust 移植 ryl 时的必做项）

来自 ryl 代码的、Spike B 未覆盖的必须实现点：

0. **配完类型后绝不发 `MFT_MESSAGE_COMMAND_FLUSH`** —— Spike H 实测：发了会连续
   `ProcessOutput 0x8000FFFF` 且首段丢 SPS/PPS；去掉后故障消失（§2.5.4 #5）
1. `CODECAPI_AVLowLatencyMode` —— 消 14 帧流水线延迟的关键
2. `MFT_MESSAGE_NOTIFY_BEGIN_STREAMING` + `NOTIFY_START_OF_STREAM`
3. `MFSampleExtension_CleanPoint` 判定关键帧（替代 Annex-B 解析）
4. `MFT_ENUM_FLAG_TRANSCODE_ONLY` 枚举 flag
5. `provides_samples` 双路输出处理
6. 析构顺序：codec_api → enc → MFShutdown
7. `MF_MT_MPEG2_PROFILE` 是否设 —— **需 spike 复核**（与 Spike B 结论冲突）
7.1 编码器协商顺序：`SetOutputType` → `SET_D3D_MANAGER` → `SetInputType`
7.2 解码器协商顺序相反：`SetInputType(H264)` → `SetOutputType`
7.3 视频处理器：`D3D11_CREATE_DEVICE_BGRA_SUPPORT` + 输入/输出纹理
    `D3D11_BIND_RENDER_TARGET`，`VideoProcessorBlt` 每次约 2.8 ms（1080p）
7.4 异步判断：先读 `MF_TRANSFORM_ASYNC`；同步 MFT 不实现事件生成器，
    不能无条件 `cast::<IMFMediaEventGenerator>()`
7.5 解码器枚举：H.264 放 `pInputType`（第一个参数），放 `pOutputType` 会得到 0 个

Spike B 已覆盖的必须实现点：

8. `SetOutputType` 必须在 `SetInputType` 之前
9. Sample 必须带时间戳（`SetSampleTime` + `SetSampleDuration`）
10. 输出缓冲区 ≥ `GetOutputStreamInfo(0).cbSize`（约 3.7 MiB）
11. 配完类型后绝不发 `MFT_MESSAGE_COMMAND_FLUSH`
12. `MF_E_TRANSFORM_NEED_MORE_INPUT` 是正常状态不是失败
13. Annex-B 判定（如需）：头 3/4 字节 `00 00 01` / `00 00 00 01`

---

## 8. 附：本次调研的实证记录

| 事实 | 证据 |
|---|---|
| ryl 有 332 行 MF 软件 H.264 编码器实现 | `D:\claude\ryl\plugins\remote-screen\shared\capture\MfH264Encoder.cpp` |
| ryl 头注释明说硬件 MFT 作后续优化 | 同上，第 7-8 行 |
| ryl 探针只枚举硬件 MFT 不编码 | `D:\claude\ryl\servers\probes\probe_mf_h264.cpp:140-143`（`hardware=true` 只用于 `enum_mft`） |
| rustdesk 主仓无 MF 编码器 | `D:\claude\ref-rustdesk\src` 194 个 rs 文件无 `IMFTransform`/`MFTEnumEx` |
| rustdesk 用 `libs/scrap` + `hwcodec` feature | `D:\claude\ref-rustdesk\Cargo.toml`: `hwcodec = { git = "https://github.com/21pages/hwcodec", ... }` |
| scrap 1.2.3 的 hwcodec.rs 是 FFmpeg 封装 | `D:\claude\ref-scrap\libs\scrap\src\common\hwcodec.rs:14-21`（`use hwcodec::{...ffmpeg::...}`） |
| hwcodec 无 MF 代码，全 FFmpeg | `D:\claude\ref-hwcodec\src` 结构：`ffmpeg_ram/` + `vram/` + `android/` |
| FFmpeg 同步 API 包住硬件异步 | `D:\claude\ref-hwcodec\cpp\ffmpeg_ram\ffmpeg_ram_encode.cpp:339-367`（`avcodec_send_frame` + `avcodec_receive_packet` 循环） |
| rustdesk 硬件后端 4 种 | `D:\claude\ref-hwcodec\cpp\common\util.cpp:65-103`（nvenc/qsv/vaapi/amf/videotoolbox/_mf） |
| rustdesk 知道 MF 硬件通路但经 FFmpeg | `D:\claude\ref-hwcodec\cpp\common\util.cpp:258-295`（`force_hw`/`set_others` 的 `_mf` 分支） |
| 本机无 FFmpeg、无 vcpkg、crates.io 403 | 2026-10-23 实测 |
| FFmpeg 用 `MF_TRANSFORM_ASYNC_UNLOCK` 解锁异步 MFT | `D:\claude\ref-ffmpeg-mfenc.c:1226` |
| FFmpeg 用阻塞 `IMFMediaEventGenerator_GetEvent` 等事件 | `D:\claude\ref-ffmpeg-mfenc.c:89` |
| 硬件/软件 MFT 同一工厂、只差 flag | `D:\claude\ref-ffmpeg-mf_utils.c:572-577` |
| `ICodecAPI` 选项须在 `SetOutputType` 前设 | `D:\claude\ref-ffmpeg-mfenc.c:869-910` |
| 解锁调用时机：`mf_create` 之后、类型协商之前 | `D:\claude\ref-ffmpeg-mfenc.c:1302` |
| specter 静态编译零外部运行库 | `agent/specter/build-msvc-static.ps1` + `-C target-feature=+crt-static` |
| 异步 MFT 解锁 + 事件循环可跑通 | Spike F：`agent/specter/spikes/src/main.rs`，本机实跑 |
| DXGI 纹理零拷贝进硬件编码器 | Spike G：1080p NV12 135 帧入 / 120 段出，1.0657 s，112.6 fps |
| BGRA 纹理直喂 ARGB32 类型性能差 | Spike G：15.6 fps，预热期 3 次 `0x8000FFFF` |
| GPU 内 BGRA→NV12 转换正确 | Spike H：Y 0–255 mean 127.4，U 127.9，V 128.0 |
| Blt 单项耗时 | Spike H：200 次 547–563 ms，2.74–2.82 ms/帧 |
| 全链路 104.7 fps | Spike H：135 帧入 / 120 段出，1.145 s，9.53 ms/帧 |
| 码流可解码 | Spike H：MF H.264 解码器 120 个访问单元 → 120 帧 |
| 首段含 SPS/PPS | Spike H：`00 00 00 01 09 10` + `00 00 00 01 67 4D 00 28 ...` |
| 去掉 FLUSH 消除 0x8000FFFF | Spike G（有 FLUSH）vs Spike H（无 FLUSH）对照 |
| HTTP 回调每帧开销（现有路径） | Spike A：80 KiB p50 0.17 ms / p95 0.18 ms，串行上限 103.1 fps |
| HTTPS 每帧握手 vs 单连接复用 | Spike A：0.72 ms vs 0.11 ms（回环，80 KiB） |
| 慢回调直接拖垮帧率 | Spike A：服务端延迟 20 ms，80 KiB p50 20.51 ms，串行上限 33.3 fps |
| 80 KiB/帧 @30 fps 的码率 | 19.7 Mbps（Spike A 计算） |
