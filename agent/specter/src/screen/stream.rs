//! 屏幕流编码管道：采集 → NV12 转换 → H.264 编码 → 帧队列（S11）。
//!
//! 本模块只负责「把桌面变成可发送的 `ScreenFrame`」，不碰网络：
//! 主循环按目标帧间隔调一次 [`ScreenStreamer::pump`]，拿到帧后用自己的
//! 传输通道（legacy 回调或 ECDH 会话包）发出去。
//!
//! 设计取舍：
//! - **不 spawn 线程**：specter 跑在 `current_thread` 运行时上，DXGI/MF 对象
//!   也不保证可以跨线程移动，推流必须在主循环里有限步进；
//! - **阻塞采集**：`AcquireNextFrame(wait_ms)` 等到新画面或帧间隔超时；
//!   采集本身是节拍源，超时返回 `NoChange` 后复用上一帧，不会忙等；
//! - **宁可丢帧不攒延迟**：复用 common 的容量 2 队列，满了丢最旧；
//! - **丢帧补关键帧**：丢帧后由 `ScreenKeyframeThrottle` 节流到 250 ms 一次，
//!   另外每 5 秒兜底一个 IDR，避免接收端长期花屏。
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use red_cell_common::demon::{
    ScreenFrame, ScreenFrameFlags, ScreenFrameQueue, ScreenKeyframeCause, ScreenKeyframeThrottle,
};
use tracing::{debug, info, warn};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE270,
};

use super::dxgi_capture::{CaptureOutcome, DxgiCapture, DxgiCaptureError};
use super::encoder::ScreenEncoder;
use super::gdi_capture::{GdiCapture, GdiCaptureError};
use super::mf_encoder::{
    DEFAULT_BITRATE_BPS, DEFAULT_FPS, EncodedPacket, MfEncoderConfig, MfEncoderError,
};
use super::nv12_converter::{INITIAL_OUTPUT_SLOT_COUNT, Nv12Converter, Nv12ConverterError};
use super::nv12_cpu_converter::{Nv12CpuConverter, Nv12CpuError, nv12_buffer_len};
use super::stream_idle::{AMF_REPEAT_LIMIT, H264_REPEAT_LIMIT, StaticRefreshPacer};
use super::stream_rebuild::RebuildBackoff;
use super::stream_session::{SessionTransition, SessionWatch};
use super::wgc_capture::{WgcCapture, WgcCaptureError, WgcOutcome};

/// 统计日志间隔，单位秒。
///
/// 30 fps 下逐帧打日志会写满磁盘；5 秒一次足够看清 fps、丢帧和编码器状态。
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// 单次抓帧等待上限，单位毫秒。
///
/// 等待本身就是节拍源：等到新帧立刻返回，超时则复用上一帧。上限 100 ms
/// 保证停流、背压与关键帧请求都能及时得到处理；低帧率场景由外层补睡。
pub const MAX_ACQUIRE_WAIT_MS: u32 = 100;

/// 硬件编码器「已送帧但长时间没有任何码流」的判定阈值。
///
/// 正常硬件编码器在收到首帧后的百毫秒级就会吐出码流。本机 AMDh264Encoder
/// 实测会停在「送 1 帧后不再发 NeedInput」的状态；超过这个时限还没有输出，
/// 说明当前驱动与这套调用方式不兼容，必须整条管道重建并降级。
const HARDWARE_STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// GPU 设备丢失/暂停后整条管道重建的最小重试间隔。
///
/// 驱动重置瞬间新设备创建也可能失败；1 秒节流避免每拍都重建 D3D11/MF，
/// 又能比零拷贝 60 秒自动重试更快把画面拉回来。
const DEVICE_LOST_REBUILD_INTERVAL: Duration = Duration::from_secs(1);

/// 零拷贝硬件直通脏包降级阈值。
///
/// 首帧阶段（尚无有效码流）累计 5 个垃圾输出，或运行中途连续 5 个垃圾输出
/// 即可判定零拷贝不兼容，无需傻等 5 秒超时，立即退回 NV12 回读硬件编码。
const ZERO_COPY_GARBAGE_FALLBACK_THRESHOLD: u64 = 5;

/// 零拷贝槽位被判定为「编码器仍持有」的最长等待时间。
///
/// 异步 MFT 正常在几十毫秒内就会完成上一帧并吐出输出事件；若某个槽位的提交
/// 序号超过该时限仍未被 `completed_frames()` 追上，说明驱动可能吞掉了输出/空
/// 输出事件。继续等待会在槽位耗尽后永久丢帧，因此超时后直接降级到 NV12 回读
/// 硬件编码，避免已出过帧后看门狗不再触发的静默卡死。
const ZERO_COPY_SLOT_STALL_TIMEOUT: Duration = Duration::from_secs(2);

/// 零拷贝自动降级后首次重试恢复的间隔。
const ZERO_COPY_RETRY_BASE_INTERVAL: Duration = Duration::from_secs(60);

/// 零拷贝连续重试失败时退避时长的上限。
const ZERO_COPY_RETRY_MAX_INTERVAL: Duration = Duration::from_secs(600);

/// 重试退避最多翻倍的次数（60s × 2^4 = 960s，再被上限钳到 600s）。
const ZERO_COPY_RETRY_BACKOFF_SHIFT_MAX: u32 = 4;

/// 零拷贝重试成功后保持健康多久才清零退避计数。
const ZERO_COPY_STABLE_RESET_INTERVAL: Duration = Duration::from_secs(300);

/// NV12 输出池扩容后保持空闲多久才尝试回收多余纹理。
const NV12_POOL_IDLE_SHRINK_INTERVAL: Duration = Duration::from_secs(30);

/// DXGI 重绑连续失败多少次后，尝试切换到 WGC 采集后端。
///
/// 连续 3 次对应 2+4+8 秒退避：足够排除一次短暂的 UAC / 分辨率抖动，
/// 又能让「远程会话断开后切回物理控制台」这类 DXGI 永久不可用的场景
/// 在十几秒内自动恢复画面，而不是永远停在最后一帧。
const DXGI_FALLBACK_AFTER_FAILURES: u32 = 3;

/// DXGI 降级尝试的最小间隔，单位秒。
///
/// WGC 也可能初始化失败；限制重试间隔，避免每次退避都创建一套
/// D3D11 设备与编码器，把显存和句柄耗光。
const DXGI_FALLBACK_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// 会话恢复后重建采集管线的失败重试间隔，单位秒。
///
/// 三个采集后端同时初始化失败属于致命状态；限制重试频率，避免每拍都
/// 创建 D3D11 设备和编码器，把显存与句柄耗光。
const RESUME_REBUILD_RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// 单拍发送失败数据报数达到该值即判定链路背压，单位个。
///
/// 一次 1080p IDR 约 125 片；30 片失败（约 1/4）说明内核发送队列已满，
/// 继续编码只会烧 CPU/GPU 而帧注定丢掉。实测 2026-11：UDP 分支每帧
/// 入队后立刻冲刷，发件箱水位恒为 0，只有 `send_to` 的 `WouldBlock`
/// 计数能真实反映背压。
const SEND_FAILURE_BACKPRESSURE_DATAGRAMS: u64 = 30;

/// 背压期间最长连续跳过提交的时间，单位微秒（1 秒）。
///
/// 超过这个时长仍处于背压，说明链路短期不会自愈；补一个 IDR，
/// 让接收端在链路恢复的第一时间重建参考链，不必等 5 秒周期兜底。
const BACKPRESSURE_MAX_SKIP_US: u64 = 1_000_000;

/// 关键帧请求的最长等待时间，单位微秒（2 秒）。
///
/// 编码器可能因为驱动兼容性问题忽略 `request_keyframe`。若不设时限，
/// `keyframe_requested` 会永久为 true，编码前背压丢帧就永远不生效。
/// 30 fps 下 2 秒足够覆盖两次 IDR 编码，超过即视为请求失效。
const KEYFRAME_REQUEST_TIMEOUT_US: u64 = 2_000_000;

/// 自适应码率下限，单位 bit/s（1.5 Mbps）。
///
/// 1080p30 H.264 低于这个码率时文字界面已经难以辨认，再降就失去远程
/// 操作价值；宁可少出几帧，也不能把画面压成马赛克。
const SCREEN_MIN_BITRATE_BPS: u32 = 1_500_000;

/// 自适应码率上限，单位 bit/s（16 Mbps）。
///
/// 1080p60 动态画面在 16 Mbps 下保持清晰且不至于拖垮常规局域网/公网链路；
/// 链路出现丢包或背压时自适应码控会自动快速回落。
const SCREEN_MAX_BITRATE_BPS: u32 = 16_000_000;

/// 码率参考基准分辨率像素数：1080p（1920 × 1080）。
const BITRATE_REFERENCE_PIXELS: f64 = 1920.0 * 1080.0;

/// 码率参考基准帧率：60 fps（对应 `DEFAULT_BITRATE_BPS` = 8 Mbps）。
const BITRATE_REFERENCE_FPS: f64 = 60.0;

/// 像素量缩放幂次：H.264 所需码率随像素数次线性增长（约 0.75 次方）。
const BITRATE_PIXEL_EXPONENT: f64 = 0.75;

/// 帧率缩放幂次：帧率翻倍时帧间冗余提高，码率约按 0.5 次方增长。
const BITRATE_FPS_EXPONENT: f64 = 0.5;

/// 按实际输出分辨率与目标帧率计算合理的初始目标码率（bit/s）。
///
/// 以 1080p60 = 8 Mbps 为锚点：720p30 约 3.1 Mbps（省带宽、缩 IDR 体积），
/// 1080p90 约 9.8 Mbps，2K/4K60 最高 16 Mbps（保小字清晰）。
fn recommended_bitrate_bps(width: u32, height: u32, fps: u32) -> u32 {
    let pixels =
        f64::from(width.max(MIN_NV12_DIMENSION)) * f64::from(height.max(MIN_NV12_DIMENSION));
    let pixel_scale = (pixels / BITRATE_REFERENCE_PIXELS).powf(BITRATE_PIXEL_EXPONENT);
    let fps_scale = (f64::from(fps.max(1)) / BITRATE_REFERENCE_FPS).powf(BITRATE_FPS_EXPONENT);
    let raw = (f64::from(DEFAULT_BITRATE_BPS) * pixel_scale * fps_scale).round() as u32;
    raw.clamp(SCREEN_MIN_BITRATE_BPS, SCREEN_MAX_BITRATE_BPS)
}

/// 每次升码率的乘数。
///
/// 取 1.1 是「慢升」：升得太快会把刚探测到的余量一次吃光，随后立刻
/// 触发丢包再降回来，形成震荡。
const BITRATE_RAISE_FACTOR: f64 = 1.1;

/// 每次降码率的乘数。
///
/// 取 0.7 是「快降」：公网 RTT 常到 200 ms，等链路压力显现时队列里
/// 已经积压了几十帧，降得不够快会让操作延迟持续数秒。
const BITRATE_LOWER_FACTOR: f64 = 0.7;

/// 码率评估周期。
///
/// 2 秒足够覆盖一次 RTT 200 ms 链路的多轮升降，又不会因为窗口太短
/// 被单个丢包尖峰带偏。
const BITRATE_EVAL_INTERVAL: Duration = Duration::from_secs(2);

/// 连续多少个「干净窗口」才允许升码率。
///
/// 取 2（约 4 秒）：单个窗口没有失败可能只是链路暂时空闲，不足以
/// 证明还有带宽余量；连续两个干净窗口才升，避免升降来回震荡。
const BITRATE_CLEAN_WINDOWS_BEFORE_RAISE: u8 = 2;

/// 编码器按新码率重建失败后的冷却时间。
///
/// 重建失败通常是编码器 MFT 初始化失败（设备移除、会话被系统回收），
/// 每 2 秒重试一次只会刷屏日志且没有成功可能，冷却 10 秒再试。
const BITRATE_REBUILD_FAILURE_COOLDOWN: Duration = Duration::from_secs(10);

/// NV12 纹理允许的最小边长，单位像素。
///
/// NV12 的色度平面宽高是亮度的一半，宽高必须是偶数且不能为 0；
/// 任何缩放结果都要先夹到这个下限再对齐偶数。
const MIN_NV12_DIMENSION: u32 = 2;

/// 自适应分辨率的高度下限，单位像素（640）。
///
/// 1366x768 降到 640 高之后正文小字已经接近 8px，再低就认不出字了；
/// 远程操作的价值是「看得清」，不是「压得小」。
const RESOLUTION_MIN_HEIGHT_PX: u32 = 640;

/// 900p 档位的缩放分子：五分之六 ≈ 0.833（1080p → 900p）。
const RESOLUTION_P900_NUM: u32 = 5;

/// 900p 档位的缩放分母。
const RESOLUTION_P900_DEN: u32 = 6;

/// 720p 档位的缩放分子：三分之二 ≈ 0.667（1080p → 720p）。
const RESOLUTION_P720_NUM: u32 = 2;

/// 720p 档位的缩放分母。
const RESOLUTION_P720_DEN: u32 = 3;

/// 连续多少个「干净窗口」才允许升分辨率。
///
/// 取 6（约 12 秒）比升码率的 2 个窗口保守得多：升分辨率会一次性把
/// 像素量抬上去 20%~44%，链路余量判断错一次就要重新花十几秒降回来，
/// 而升码率只动 10%，试错成本低。
const RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE: u8 = 6;

/// 转换器按新分辨率重建失败后的冷却时间。
///
/// 失败原因和码率重建相同（MFT 初始化失败、设备移除）；分辨率重建还多一次
/// NV12 纹理分配，显存紧张时更容易失败，同样冷却 10 秒避免每窗口重试刷屏。
const RESOLUTION_REBUILD_FAILURE_COOLDOWN: Duration = Duration::from_secs(10);

/// 自适应「升档」重建（升码率或升分辨率）之间的最短间隔，单位秒。
///
/// AMDh264Encoder 新建后要 3–5 秒才稳定出码流，且每次重建都会强制一个
/// 3440x1440 的 IDR。生产日志（2026-11-11 06:42–06:51）显示升码率每
/// 4.04 秒触发一次重建，编码器永远停在预热态，`encode_fps` 只有 2.4–5.2。
/// 降档是救火动作，不受这个间隔限制。
const ENCODER_REBUILD_MIN_INTERVAL: Duration = Duration::from_secs(30);

/// 吞吐判据的健康线：窗口内出帧数达到「目标帧率 × 该比例」才算编码器跟得上。
///
/// 取 0.5 是留出驱动抖动与静止画面的余量：桌面静止时编码器会跳过重复画面，
/// 有效出帧本来就低于 30 fps；低于一半（3440x1440 下约 15 fps）则明确是
/// 编码器产能不足，而不是画面没变化。
const THROUGHPUT_HEALTHY_FRACTION: f64 = 0.5;

/// 编码吞吐降档触发线：窗口出帧量低于目标帧率该比例视为编码产能不足。
///
/// 0.5 只是「编码器是否还活着」的健康线；降档线取 0.9：
/// 3440×1440@60 实测约 43 fps（72%）→ 900p，900p 约 50 fps（84%）
/// 仍低于 90% 目标，会继续降到 720p 档直到稳定接近 60 fps。
const THROUGHPUT_DOWNGRADE_FRACTION: f64 = 0.9;

/// 判断画面是否真的有新帧：抓帧成功数占「成功+无变化」比例达到该值。
///
/// 桌面静止或源帧率本身低于目标时，无变化返回会占多数；此时出帧少不是
/// 编码器产能问题，不能据此降分辨率。
const SOURCE_BUSY_FRACTION: f64 = 0.75;

/// 连续多少个 2 秒窗口吞吐不足才触发布局降档。
///
/// 3 个窗口约 6 秒，覆盖编码器启动/重建预热，避免偶发抖动误降档。
const RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS: u8 = 3;

/// 自适应分辨率档位。
///
/// 只降「输出尺寸」，采集仍是原生桌面纹理：DXGI 复制不能改分辨率，
/// 缩小由视频处理器在 GPU 内做重采样，不额外拷贝显存。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolutionTier {
    /// 原生分辨率，不做缩放（默认档位）。
    Native,
    /// 约 900p：1080p 桌面输出 900x506 级尺寸，像素量降约 31%。
    P900,
    /// 约 720p：最低档位，1080p 桌面输出 720x404 级尺寸，像素量降约 56%。
    P720,
}

impl ResolutionTier {
    /// 档位对应的缩放比例（分子, 分母）。原生档位为 1/1。
    fn scale_ratio(self) -> (u32, u32) {
        match self {
            Self::Native => (1, 1),
            Self::P900 => (RESOLUTION_P900_NUM, RESOLUTION_P900_DEN),
            Self::P720 => (RESOLUTION_P720_NUM, RESOLUTION_P720_DEN),
        }
    }

    /// 下一档更低的分辨率；已经是最低档时返回 `None`。
    fn next_lower(self) -> Option<Self> {
        match self {
            Self::Native => Some(Self::P900),
            Self::P900 => Some(Self::P720),
            Self::P720 => None,
        }
    }

    /// 下一档更高的分辨率；已经是原生档时返回 `None`。
    fn next_higher(self) -> Option<Self> {
        match self {
            Self::Native => None,
            Self::P900 => Some(Self::Native),
            Self::P720 => Some(Self::P900),
        }
    }

    /// 画质高低序：数值越大分辨率越高（原生=2，900p=1，720p=0）。
    ///
    /// 只用于区分「升档」和「降档」：升档要过重建冷却，降档不需要。
    fn quality_rank(self) -> u8 {
        match self {
            Self::P720 => 0,
            Self::P900 => 1,
            Self::Native => 2,
        }
    }

    /// 档位名称，只用于日志与调试输出。
    fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::P900 => "900p",
            Self::P720 => "720p",
        }
    }
}

/// 把边长对齐到 NV12 要求的偶数，并且不小于 2。
fn align_nv12_dimension(value: u32) -> u32 {
    value.max(MIN_NV12_DIMENSION) & !1
}

/// 按用户指定的最大输出高度等比压低分辨率；原分辨率已不超过上限时原样返回。
///
/// 用于把 2K/4K 桌面在 GPU 视频处理器阶段直接降到 1080p / 720p，显著减少
/// 显存带宽、编码耗时与 UDP 分片数。
fn apply_max_height_cap(width: u32, height: u32, max_height: Option<u32>) -> (u32, u32) {
    let base_width = align_nv12_dimension(width);
    let base_height = align_nv12_dimension(height);
    let Some(cap) = max_height else {
        return (base_width, base_height);
    };
    if cap == 0 || base_height <= cap {
        return (base_width, base_height);
    }
    let target_height = align_nv12_dimension(cap.max(RESOLUTION_MIN_HEIGHT_PX.min(base_height)))
        .clamp(MIN_NV12_DIMENSION, base_height);
    let target_width = align_nv12_dimension(base_width.saturating_mul(target_height) / base_height)
        .clamp(MIN_NV12_DIMENSION, base_width);
    (target_width, target_height)
}

/// 按档位计算**旋转后**的输出尺寸（编码器输入）。
///
/// `base_width` / `base_height` 必须是旋转后的尺寸：90°/270° 时调用方
/// 先互换宽高，否则缩放后的画面比例会被拉歪。
/// 规则：乘档位比例 → 对齐偶数 → 高度不低于可读性下限 → 宽度按比例回算。
fn scale_dimensions(base_width: u32, base_height: u32, tier: ResolutionTier) -> (u32, u32) {
    let base_width = align_nv12_dimension(base_width);
    let base_height = align_nv12_dimension(base_height);
    let (numerator, denominator) = tier.scale_ratio();

    let mut width = align_nv12_dimension(base_width.saturating_mul(numerator) / denominator);
    let mut height = align_nv12_dimension(base_height.saturating_mul(numerator) / denominator);

    // 小屏（例如 1366x768）降到 720p 后高度只剩 512，低于可读性下限。
    // 此时把高度抬回下限，宽度按同一比例回算，保持画面不被拉伸。
    let min_height = RESOLUTION_MIN_HEIGHT_PX.min(base_height);
    if height < min_height {
        height = min_height;
        width = align_nv12_dimension(base_width.saturating_mul(height) / base_height);
    }

    (width.clamp(MIN_NV12_DIMENSION, base_width), height.clamp(MIN_NV12_DIMENSION, base_height))
}

/// 旋转 90°/270° 时，旋转后的宽高与采集纹理互换。
fn rotation_swaps_dimensions(rotation: DXGI_MODE_ROTATION) -> bool {
    rotation == DXGI_MODE_ROTATION_ROTATE90 || rotation == DXGI_MODE_ROTATION_ROTATE270
}

/// 判断零拷贝槽位等待是否已超过降级阈值。
///
/// 抽成纯函数便于单测覆盖起点为空、刚等待、刚好到期和超时几种情况。
fn slot_wait_timed_out(busy_since: Option<Instant>, now: Instant, timeout: Duration) -> bool {
    busy_since.is_some_and(|since| now.saturating_duration_since(since) >= timeout)
}

/// 判断零拷贝硬件输出是否已进入需要降级的脏包状态。
///
/// 首帧阶段看累计垃圾数；运行中途只看连续垃圾数，避免偶发单个坏样本误触发。
fn zero_copy_garbage_should_fallback(
    emitted_packets: u64,
    garbage_outputs: u64,
    consecutive_garbage_outputs: u64,
) -> bool {
    (emitted_packets == 0 && garbage_outputs >= ZERO_COPY_GARBAGE_FALLBACK_THRESHOLD)
        || consecutive_garbage_outputs >= ZERO_COPY_GARBAGE_FALLBACK_THRESHOLD
}

/// 按连续失败次数计算零拷贝重试退避：60s、120s、240s...，封顶 600s。
fn zero_copy_retry_delay(attempts: u32) -> Duration {
    // 测试构建可用环境变量缩短重试间隔，便于故障注入验证完整状态机。
    #[cfg(test)]
    if let Some(ms) = std::env::var("SPECTER_TEST_ZERO_COPY_RETRY_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
    {
        return Duration::from_millis(ms);
    }
    let shift = attempts.saturating_sub(1).min(ZERO_COPY_RETRY_BACKOFF_SHIFT_MAX);
    ZERO_COPY_RETRY_BASE_INTERVAL.saturating_mul(1u32 << shift).min(ZERO_COPY_RETRY_MAX_INTERVAL)
}

/// NV12 输出池空闲缩容的等待时长；测试构建支持用环境变量缩短。
fn nv12_pool_idle_shrink_interval() -> Duration {
    #[cfg(test)]
    if let Some(ms) = std::env::var("SPECTER_TEST_NV12_SHRINK_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
    {
        return Duration::from_millis(ms);
    }
    NV12_POOL_IDLE_SHRINK_INTERVAL
}

/// 计算空闲缩池后至少保留的槽位数：不低于初始值，也不能回收当前静帧槽位。
fn nv12_pool_shrink_target(current: usize, initial: usize, last_slot: usize) -> usize {
    initial.max(last_slot.saturating_add(1)).min(current)
}

/// 窗口内编码吞吐是否达标。
///
/// 达标线 = 目标帧率 × `THROUGHPUT_HEALTHY_FRACTION` × 窗口秒数。
/// 低于这条线说明编码器没跟上输入节拍（预热、驱动降频、GPU 排队）；
/// 此时链路不会报任何错，把它当成「干净窗口」会让自适应逻辑升档重建，
/// 反而把帧率压得更低。
fn throughput_is_healthy(encoded_delta: u64, window: Duration, target_fps: u32) -> bool {
    if window.is_zero() {
        return false;
    }
    let required = f64::from(target_fps) * THROUGHPUT_HEALTHY_FRACTION * window.as_secs_f64();
    encoded_delta as f64 >= required
}

/// 窗口内是否属于「画面有持续更新，但编码输出明显低于目标帧率」。
fn throughput_is_limited(
    emitted_delta: u64,
    captured_delta: u64,
    no_change_delta: u64,
    window: Duration,
    target_fps: u32,
) -> bool {
    if window.is_zero() || target_fps == 0 {
        return false;
    }
    let capture_attempts = captured_delta.saturating_add(no_change_delta);
    if capture_attempts == 0 {
        return false;
    }
    let source_busy_ratio = captured_delta as f64 / capture_attempts as f64;
    if source_busy_ratio < SOURCE_BUSY_FRACTION {
        return false;
    }
    let required = f64::from(target_fps) * THROUGHPUT_DOWNGRADE_FRACTION * window.as_secs_f64();
    (emitted_delta as f64) < required
}

/// 编码吞吐降档后，是否允许自动升回某个档位。
///
/// 降档时会把「该档位就是当前吞吐上限」记成 cap；只有不高于 cap 的档位
/// 才能自动升回去，否则会在低帧率档位稳定后反复升回原生档再降回来。
fn resolution_raise_allowed(tier: ResolutionTier, cap: Option<ResolutionTier>) -> bool {
    cap.is_none_or(|cap| tier.quality_rank() <= cap.quality_rank())
}

/// 自适应升档（升码率 / 升分辨率）是否已过重建冷却。
///
/// 编码器每次重建都要重新预热 3–5 秒，并强制一个原生分辨率 IDR；
/// 间隔太短的「升档」等于不停重启编码器。
fn adaptive_raise_ready(last_rebuild_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_rebuild_at) >= ENCODER_REBUILD_MIN_INTERVAL
}

/// 把累计耗时换算成「每帧平均毫秒数」；计数为 0 时返回 0，避免除零。
fn average_ms(total: Duration, count: u64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    total.as_secs_f64() * 1000.0 / count as f64
}

/// 把一帧已编码码流包装成线上帧。
///
/// 阶段 1a 不拆分片：`fragment_index = 0`、`fragment_total = 1`。
/// 抽成自由函数是为了让字段映射可以脱离 DXGI 做单元测试。
fn packet_to_screen_frame(
    frame_seq: u32,
    capture_ts_us: u64,
    packet: EncodedPacket,
    is_hardware: bool,
) -> ScreenFrame {
    let base_flags =
        if packet.keyframe { ScreenFrameFlags::keyframe() } else { ScreenFrameFlags::default() };
    let flags = base_flags.with_encoder(is_hardware);
    ScreenFrame {
        frame_seq,
        capture_ts_us,
        flags,
        fragment_index: 0,
        fragment_total: 1,
        // 直接移走编码器产出的码流缓冲，避免每帧再做一次整包 clone。
        payload: packet.data,
    }
}

/// 创建 D3D11 WARP 设备时请求的特性等级。
///
/// WARP 支持 11_0；保留 10_1 是为了兼容极老的 Windows 运行时。
const WARP_FEATURE_LEVELS: [windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL; 2] =
    [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];

/// 采集后端：DXGI 优先，WGC 次选，GDI 最后兜底。
///
/// 用枚举而不是多个可空字段，保证「当前到底在走哪条路」只有一种合法状态。
enum CaptureBackend {
    /// DXGI Desktop Duplication，正常硬件机器走这条。
    Dxgi(DxgiCapture),
    /// Windows Graphics Capture，DXGI 不支持的虚拟机 / Basic Display 走这条。
    Wgc(WgcBackend),
    /// GDI BitBlt，WGC 也不可用时的最后兜底。
    Gdi(GdiBackend),
}

/// WGC 后端的完整状态。
///
/// WGC 输出 GPU 纹理，回读后是 CPU 上的 BGRA；转换与编码都在 CPU / 软件
/// 编码器上完成，和 GDI 兜底共用同一套已验证的下游链路。
struct WgcBackend {
    /// WGC 主屏采集器。
    capture: WgcCapture,
    /// CPU 版 BGRA → NV12 转换器。
    cpu_converter: Nv12CpuConverter,
    /// 最近一帧 NV12。桌面静止时 WGC 不再产生新帧，重复提交它避免黑屏。
    last_nv12: Vec<u8>,
}

impl WgcBackend {
    /// 采集宽度，单位像素。
    fn width(&self) -> u32 {
        self.capture.width()
    }

    /// 采集高度，单位像素。
    fn height(&self) -> u32 {
        self.capture.height()
    }

    /// WGC 使用的 D3D11 设备。
    fn device(&self) -> &ID3D11Device {
        self.capture.device()
    }

    /// WGC 使用的 D3D11 设备上下文。
    fn context(&self) -> &ID3D11DeviceContext {
        self.capture.context()
    }
}

/// GDI 兜底后端的完整状态。
///
/// 像素从 BitBlt 出来就在 CPU 内存里，因此转换也在 CPU 上做；
/// WARP 设备只留给软件编码器创建暂存纹理，不参与画面转换。
struct GdiBackend {
    /// BitBlt + GetDIBits 采集器。
    capture: GdiCapture,
    /// CPU 版 BGRA → NV12 转换器。
    cpu_converter: Nv12CpuConverter,
    /// WARP 设备；软件编码器构造时需要它创建暂存纹理。
    device: ID3D11Device,
    /// WARP 设备上下文。
    context: ID3D11DeviceContext,
}

impl GdiBackend {
    /// 当前采集宽度，单位像素。
    fn width(&self) -> u32 {
        self.capture.width()
    }

    /// 当前采集高度，单位像素。
    fn height(&self) -> u32 {
        self.capture.height()
    }

    /// WARP 设备的只读引用。
    fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// WARP 设备上下文的只读引用。
    fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }
}

impl CaptureBackend {
    /// 当前后端的 D3D11 设备。
    fn device(&self) -> &ID3D11Device {
        match self {
            Self::Dxgi(capture) => capture.device(),
            Self::Wgc(backend) => backend.device(),
            Self::Gdi(backend) => backend.device(),
        }
    }

    /// 当前后端的 D3D11 设备上下文。
    fn context(&self) -> &ID3D11DeviceContext {
        match self {
            Self::Dxgi(capture) => capture.context(),
            Self::Wgc(backend) => backend.context(),
            Self::Gdi(backend) => backend.context(),
        }
    }

    /// 采集宽度，单位像素。
    fn width(&self) -> u32 {
        match self {
            Self::Dxgi(capture) => capture.width(),
            Self::Wgc(backend) => backend.width(),
            Self::Gdi(backend) => backend.width(),
        }
    }

    /// 采集高度，单位像素。
    fn height(&self) -> u32 {
        match self {
            Self::Dxgi(capture) => capture.height(),
            Self::Wgc(backend) => backend.height(),
            Self::Gdi(backend) => backend.height(),
        }
    }

    /// 显示器旋转方向；GDI 路径不读旋转信息，按 0° 处理。
    fn rotation(&self) -> DXGI_MODE_ROTATION {
        match self {
            Self::Dxgi(capture) => capture.rotation(),
            // WGC 交给我们的已经是合成后的画面，不需要再单独处理旋转。
            Self::Wgc(_) => DXGI_MODE_ROTATION_IDENTITY,
            Self::Gdi(_) => DXGI_MODE_ROTATION_IDENTITY,
        }
    }

    /// 后端名称，只用于日志。
    fn kind(&self) -> &'static str {
        match self {
            Self::Dxgi(_) => "dxgi",
            Self::Wgc(_) => "wgc",
            Self::Gdi(_) => "gdi",
        }
    }

    /// 当前采集的显示器下标（0=主屏）；非 DXGI 兜底后端恒返回 0。
    fn monitor_index(&self) -> u8 {
        match self {
            Self::Dxgi(capture) => u8::try_from(capture.monitor_index()).unwrap_or(0),
            Self::Wgc(_) | Self::Gdi(_) => 0,
        }
    }

    /// 检测到的显示器总数；非 DXGI 兜底后端恒返回 1。
    fn monitor_count(&self) -> u8 {
        match self {
            Self::Dxgi(capture) => u8::try_from(capture.monitor_count()).unwrap_or(1).max(1),
            Self::Wgc(_) | Self::Gdi(_) => 1,
        }
    }

    /// 当前显示器在虚拟桌面坐标系中的矩形区域（供 2600 输入坐标映射）。
    fn desktop_rect(&self) -> Option<(i32, i32, i32, i32)> {
        match self {
            Self::Dxgi(capture) => Some(capture.desktop_rect().as_tuple()),
            Self::Wgc(_) | Self::Gdi(_) => None,
        }
    }
}

/// 帧转换器：DXGI 路径走 GPU，GDI 路径走 CPU。
///
/// 两条路的输入和输出布局不同：DXGI 给的是 GPU 纹理，GDI 给的是 CPU 内存。
/// 用枚举把「转换器类型」显式绑定到采集后端，避免把 CPU 帧误送进 GPU 路径。
enum FrameConverter {
    /// GPU 版：BGRA 纹理 → NV12 纹理，像素不过 CPU。
    Gpu(Nv12Converter),
    /// CPU 版：BGRA 内存 → NV12 内存，供 GDI 兜底使用。
    Cpu(Nv12CpuConverter),
}

impl FrameConverter {
    /// 转换后宽度，单位像素。
    fn width(&self) -> u32 {
        match self {
            Self::Gpu(converter) => converter.width(),
            Self::Cpu(converter) => converter.width(),
        }
    }

    /// 转换后高度，单位像素。
    fn height(&self) -> u32 {
        match self {
            Self::Gpu(converter) => converter.height(),
            Self::Cpu(converter) => converter.height(),
        }
    }

    /// 转换器类型，只用于日志。
    fn kind(&self) -> &'static str {
        match self {
            Self::Gpu(_) => "gpu",
            Self::Cpu(_) => "cpu",
        }
    }

    /// 取 GPU 路径的输出纹理；CPU 路径恒为 `None`。
    fn gpu_texture(&self, slot: usize) -> Option<&ID3D11Texture2D> {
        match self {
            Self::Gpu(converter) => converter.texture(slot),
            Self::Cpu(_) => None,
        }
    }

    /// 取 GPU 路径指定槽位的纹理数组层号；CPU 路径恒为 `None`。
    fn gpu_texture_slice(&self, slot: usize) -> Option<u32> {
        match self {
            Self::Gpu(converter) => converter.slice_index(slot),
            Self::Cpu(_) => None,
        }
    }

    /// 下一次 GPU 转换要写入的槽位（纹理数组层）。
    fn next_slot_index(&self) -> usize {
        match self {
            Self::Gpu(converter) => converter.next_slot_index(),
            Self::Cpu(_) => 0,
        }
    }

    /// NV12 输出槽位数量；CPU 路径恒为 1。
    fn slot_count(&self) -> usize {
        match self {
            Self::Gpu(converter) => converter.slot_count(),
            Self::Cpu(_) => 1,
        }
    }

    /// 按需扩容一张 GPU 输出纹理；CPU 路径无池可扩。
    fn grow_slot(&mut self) -> Result<Option<usize>, Nv12ConverterError> {
        match self {
            Self::Gpu(converter) => converter.grow_slot(),
            Self::Cpu(_) => Ok(None),
        }
    }

    /// 空闲回收尾部多余 GPU 输出纹理；CPU 路径没有纹理池。
    fn shrink_slots(&mut self, target: usize) -> Result<usize, Nv12ConverterError> {
        match self {
            Self::Gpu(converter) => converter.shrink_to(target),
            Self::Cpu(_) => Ok(0),
        }
    }
    /// 把 DXGI 抓到的 BGRA 纹理转成 NV12；仅 GPU 路径可用。
    fn convert_texture(&mut self, texture: &ID3D11Texture2D) -> Result<usize, ScreenStreamError> {
        match self {
            Self::Gpu(converter) => converter.convert(texture).map_err(ScreenStreamError::Convert),
            Self::Cpu(_) => {
                Err(ScreenStreamError::ConverterMode { expected: "gpu", actual: "cpu" })
            }
        }
    }
}

/// 按采集后端创建转换器与编码器。
///
/// - DXGI：GPU 转换器 + 硬件优先编码器；
/// - WGC / GDI：CPU 转换器 + 强制软件编码器。原因是这两条降级路径
///   面向的虚拟机 / Basic Display 环境不支持 `ID3D11VideoDevice`
///   （实测 `E_NOINTERFACE 0x80004002`），GPU 视频处理器建不出来。
///
/// `force_software` 只影响 DXGI 路径；WGC / GDI 路径本来就只能软件编码。
fn build_components(
    capture: &CaptureBackend,
    force_software: bool,
    allow_zero_copy: bool,
    target_fps: u32,
    max_output_height: Option<u32>,
) -> Result<(FrameConverter, ScreenEncoder), ScreenStreamError> {
    // 传 0 让底层按实际输出分辨率 × 目标帧率自动计算最匹配的初始码率。
    build_components_at_bitrate(
        capture,
        force_software,
        allow_zero_copy,
        0,
        target_fps,
        max_output_height,
    )
}

/// 按指定码率、目标帧率与分辨率上限创建转换器与编码器。
///
/// 与 [`build_components`] 的唯一区别是码率可调，供自适应码率重建编码器
/// 时复用；采集后端与软件/硬件编码的选择规则完全一致。
fn build_components_at_bitrate(
    capture: &CaptureBackend,
    force_software: bool,
    allow_zero_copy: bool,
    bitrate_bps: u32,
    target_fps: u32,
    max_output_height: Option<u32>,
) -> Result<(FrameConverter, ScreenEncoder), ScreenStreamError> {
    let width = capture.width();
    let height = capture.height();

    match capture {
        CaptureBackend::Dxgi(_) => {
            // 先按旋转后尺寸叠加用户分辨率上限：若不需要缩放就走原生转换器，
            // 需要缩放则在 GPU VideoProcessor 里直接下采样，不经过 CPU。
            let (base_width, base_height) = if rotation_swaps_dimensions(capture.rotation()) {
                (height, width)
            } else {
                (width, height)
            };
            let (out_width, out_height) =
                apply_max_height_cap(base_width, base_height, max_output_height);
            let converter = if out_width == align_nv12_dimension(base_width)
                && out_height == align_nv12_dimension(base_height)
            {
                Nv12Converter::new(
                    capture.device(),
                    capture.context(),
                    width,
                    height,
                    capture.rotation(),
                )?
            } else {
                Nv12Converter::new_scaled(
                    capture.device(),
                    capture.context(),
                    width,
                    height,
                    capture.rotation(),
                    out_width,
                    out_height,
                )?
            };
            let bitrate_bps = if bitrate_bps == 0 {
                recommended_bitrate_bps(converter.width(), converter.height(), target_fps)
            } else {
                bitrate_bps
            };
            let config = MfEncoderConfig::new(
                converter.width(),
                converter.height(),
                target_fps,
                bitrate_bps,
            );
            // force_software=true 用于硬件卡死看门狗：跳过硬件枚举。
            let encoder = if force_software {
                ScreenEncoder::new_software(capture.device(), capture.context(), config)?
            } else {
                ScreenEncoder::new_with_options(
                    capture.device(),
                    capture.context(),
                    config,
                    allow_zero_copy,
                )?
            };
            Ok((FrameConverter::Gpu(converter), encoder))
        }
        // WGC 和 GDI 的像素最终都在 CPU 内存里，走同一条转换与软件编码链路。
        CaptureBackend::Wgc(_) | CaptureBackend::Gdi(_) => {
            let bitrate_bps = if bitrate_bps == 0 {
                recommended_bitrate_bps(width, height, target_fps)
            } else {
                bitrate_bps
            };
            let config = MfEncoderConfig::new(width, height, target_fps, bitrate_bps);
            let converter = Nv12CpuConverter::new(width, height)?;
            let encoder = ScreenEncoder::new_software(capture.device(), capture.context(), config)?;
            Ok((FrameConverter::Cpu(converter), encoder))
        }
    }
}

/// 创建采集后端：先试 DXGI，再试 WGC，最后退回 GDI。
///
/// 参考 `D:\claude\ryl\plugins\remote-screen\shared\capture\ScreenCapturer.cpp`
/// 的降级顺序。失败原因必须完整记日志：现场就是靠 `0x887A0004` 才定位到
/// Basic Display Adapter 不支持 Desktop Duplication；WGC 在虚拟机上实测
/// 单帧回读约 6 ms，比 GDI 的 160 ms 快约 25 倍。
fn create_capture_backend(monitor_index: usize) -> Result<CaptureBackend, ScreenStreamError> {
    // 排障开关：真机 DXGI 正常时也要能单独验证降级链路，
    // 否则兜底代码只有到虚拟机上才会第一次执行。
    match std::env::var("SPECTER_SCREEN_CAPTURE") {
        Ok(value) if value.eq_ignore_ascii_case("gdi") => {
            warn!("SPECTER_SCREEN_CAPTURE=gdi：按配置强制使用 GDI 兜底采集");
            return create_gdi_backend();
        }
        Ok(value) if value.eq_ignore_ascii_case("wgc") => {
            warn!("SPECTER_SCREEN_CAPTURE=wgc：按配置强制使用 WGC 采集");
            return create_wgc_backend().map(CaptureBackend::Wgc);
        }
        _ => {}
    }

    match DxgiCapture::new_for_monitor(monitor_index) {
        Ok(capture) => Ok(CaptureBackend::Dxgi(capture)),
        Err(error) => {
            warn!(
                error = %error,
                "DXGI 桌面采集初始化失败，改用 WGC 采集（分辨率与帧率不变）"
            );
            match create_wgc_backend() {
                Ok(backend) => Ok(CaptureBackend::Wgc(backend)),
                Err(wgc_error) => {
                    warn!(
                        error = %wgc_error,
                        "WGC 采集初始化失败，改用 GDI BitBlt 最后兜底"
                    );
                    create_gdi_backend()
                }
            }
        }
    }
}

/// 创建 WGC 后端：GPU 纹理采集 + CPU NV12 转换 + 软件编码。
fn create_wgc_backend() -> Result<WgcBackend, ScreenStreamError> {
    let capture = WgcCapture::new()?;
    let width = capture.width();
    let height = capture.height();
    let cpu_converter = Nv12CpuConverter::new(width, height)?;
    let last_nv12 = vec![0; nv12_buffer_len(width, height)];
    info!(width, height, "WGC 采集已就绪（GPU 纹理 → staging 回读 → CPU NV12 → 软件 H.264）");
    Ok(WgcBackend { capture, cpu_converter, last_nv12 })
}

/// 创建 GDI 兜底后端：BitBlt 采集 + CPU NV12 转换 + WARP 软件编码。
fn create_gdi_backend() -> Result<CaptureBackend, ScreenStreamError> {
    let capture = GdiCapture::new()?;
    let (device, context) = create_warp_device()?;
    let cpu_converter = Nv12CpuConverter::new(capture.width(), capture.height())?;
    info!(
        width = capture.width(),
        height = capture.height(),
        "GDI 兜底采集已就绪（BitBlt → CPU NV12 → 软件 H.264）"
    );
    Ok(CaptureBackend::Gdi(GdiBackend { capture, cpu_converter, device, context }))
}

/// 创建 D3D11 WARP 软件设备，供 GDI 兜底路径的软件编码器使用。
///
/// 为什么不用原来的适配器：Basic Display Adapter 连 `D3D11CreateDevice`
/// 都返回 `DXGI_ERROR_UNSUPPORTED`，只能走 WARP（CPU 光栅化）。
/// 先带 `VIDEO_SUPPORT` 尝试（部分机器能借此暴露视频能力），
/// 不支持时退回纯 BGRA；软件编码器只要求能创建 NV12 暂存纹理。
fn create_warp_device() -> Result<(ID3D11Device, ID3D11DeviceContext), ScreenStreamError> {
    /// 两次尝试的 (创建标志, 日志名称)。
    const ATTEMPTS: [(D3D11_CREATE_DEVICE_FLAG, &str); 2] = [
        (
            D3D11_CREATE_DEVICE_FLAG(
                D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 | D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0,
            ),
            "BGRA+VIDEO",
        ),
        (D3D11_CREATE_DEVICE_FLAG(D3D11_CREATE_DEVICE_BGRA_SUPPORT.0), "BGRA"),
    ];

    let mut last_message = String::from("未执行任何创建尝试");
    for (flags, label) in ATTEMPTS {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL_11_0;
        // SAFETY: 不传适配器表示由驱动类型决定设备；输出槽都是栈上变量，
        // 成功后 COM 对象由本函数持有并交给调用方。
        let result = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE(std::ptr::null_mut()),
                flags,
                Some(&WARP_FEATURE_LEVELS),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut feature_level),
                Some(&mut context),
            )
        };
        match result {
            Ok(()) => match (device, context) {
                (Some(device), Some(context)) => {
                    info!(
                        flags = label,
                        feature_level = feature_level.0,
                        "已创建 D3D11 WARP 设备（GDI 兜底）"
                    );
                    return Ok((device, context));
                }
                _ => last_message = String::from("D3D11CreateDevice 成功但没有返回设备或上下文"),
            },
            Err(error) => {
                warn!(error = %error, flags = label, "创建 D3D11 WARP 设备失败");
                last_message = format!("{error}");
            }
        }
    }
    Err(ScreenStreamError::WarpDevice { message: last_message })
}

/// 本拍提交给编码器的帧类型，决定 `poll` 之后如何结算复送节拍。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmitKind {
    /// 真实新帧：编码成功后打开复送窗口。
    Real,
    /// 桌面静止时的上一帧复送：结果直接累计到复送窗口。
    Repeat,
}

/// 已提交、但还没在 `poll` 之后结算的帧。
#[derive(Clone, Copy, Debug)]
enum PendingSubmit {
    /// 真实新帧已提交。
    Real {
        /// 编码器是否接收了这次提交；`false` 表示背压丢弃。
        accepted: bool,
    },
    /// 复送帧已提交。
    Repeat {
        /// 编码器是否接收了这次提交；`false` 表示背压丢弃。
        accepted: bool,
    },
}

/// 屏幕流编码管道。
pub struct ScreenStreamer {
    /// 桌面采集后端：DXGI 优先，GDI 兜底。
    capture: CaptureBackend,
    /// BGRA → NV12 转换器：DXGI 走 GPU，GDI 走 CPU。
    converter: FrameConverter,
    /// H.264 编码器（硬件优先，软件兜底）。
    encoder: ScreenEncoder,
    /// 零拷贝硬件路径被看门狗判定异常后置位，后续重建固定走 NV12 回读硬件编码。
    force_cpu_input_hardware: bool,
    /// 待发送帧队列，容量 2，满时丢最旧。
    queue: ScreenFrameQueue,
    /// 关键帧请求节流器（丢帧 250 ms、兜底 5 秒）。
    throttle: ScreenKeyframeThrottle,
    /// 下一个帧序号，从 0 起单调递增。
    frame_seq: u32,
    /// 推流起始时刻，用于生成微秒级采集时间戳。
    started: Instant,
    /// 上一次统计日志时刻。
    last_stats: Instant,
    /// 累计成功提交给编码器的帧数。
    submitted_frames: u64,
    /// 累计从编码器取出的码流段数。
    emitted_packets: u64,
    /// 上一次打统计时的 `emitted_packets`，用来算窗口内的真实帧率。
    last_emitted_packets: u64,
    /// 累计调用 pump 的次数；用于判断主循环是否按目标帧率推进。
    pump_calls: u64,
    /// 其中编码器已就绪、允许送帧的次数。
    input_ready_calls: u64,
    /// 成功抓到新画面的次数。
    captured_frames: u64,
    /// 抓帧时桌面无变化（DXGI 返回 NoChange）的次数。
    no_change_calls: u64,
    /// 编码器拒收（背压）的次数。
    submit_rejected: u64,
    /// 上一次成功转换出的 NV12 槽位；桌面静止时重复提交它。
    last_slot: Option<usize>,
    /// 每个零拷贝槽位最近一次被编码器接收时的累计提交帧序号；0 表示尚未提交。
    ///
    /// 编码器按 FIFO 消费，`completed_frames()` 追上该序号之前不能再次覆盖对应
    /// 纹理数组层，否则会毁掉编码器仍在读取的画面。
    slot_last_submit_serial: Vec<u64>,
    /// 零拷贝下一个槽位因编码器尚未完成而开始等待的时刻；槽位可用时清空。
    ///
    /// 用于识别驱动丢失输出事件导致的槽位永久占用，超时后降级到 CPU 回读。
    zero_copy_slot_busy_since: Option<Instant>,
    /// 零拷贝自动降级后，下一次尝试恢复显存直通的时刻；`Some` 表示自动回退等待中。
    zero_copy_retry_at: Option<Instant>,
    /// 零拷贝自动降级/重试失败的连续次数，用于指数退避。
    zero_copy_retry_attempts: u32,
    /// 零拷贝重试成功后开始保持健康的时刻；稳定足够久后清零退避计数。
    zero_copy_recovered_at: Option<Instant>,
    /// NV12 输出池最近一次扩容或进入缩容观察的时刻；用于空闲回收。
    last_pool_growth_at: Option<Instant>,
    /// 静帧复送节拍器；模型对齐 rustdesk `static_refresh`。
    static_refresh: StaticRefreshPacer,
    /// 当前管道的目标帧率，单位 fps；用于编码器配置与吞吐健康线。
    target_fps: u32,
    /// 当前主循环的目标帧间隔；静帧复送按同一节拍推进。
    target_interval: Duration,
    /// 本拍已提交、等待 `poll` 后结算的帧；`None` 表示本拍没有提交。
    pending_submit: Option<PendingSubmit>,
    /// 最后一次拿到编码输出的时刻；硬件卡死看门狗据此判断。
    last_output_at: Instant,
    /// 桌面静止期间复用上一帧的次数。
    idle_reused: u64,
    /// 桌面复制失效后的重试节拍；避免每拍重建整条管道。
    rebuild_backoff: RebuildBackoff,
    /// 上一次尝试从 DXGI 降级到 WGC/GDI 的时刻；`None` 表示尚未尝试。
    last_dxgi_fallback_at: Option<Instant>,
    /// 桌面会话状态看门狗；RDP 断开/恢复时触发采集管线重建。
    session_watch: SessionWatch,
    /// 会话恢复后是否还需要重建采集管线（重建失败时保持为 true 重试）。
    pending_resume_rebuild: bool,
    /// 上一次会话恢复重建尝试时刻，用于失败重试限流。
    last_resume_rebuild_at: Option<Instant>,
    /// GPU 设备丢失后整链重建尝试时刻；`Some` 表示正在按 1 秒间隔重试。
    last_device_lost_rebuild_at: Option<Instant>,
    /// 采集阶段累计耗时（DXGI 抓帧 / WGC 回读 / GDI BitBlt），用于定位瓶颈。
    capture_elapsed: Duration,
    /// 累计 BGRA → NV12 转换耗时（CPU 降级路径）。
    convert_elapsed: Duration,
    /// 累计提交编码器耗时（含软件编码本身的时间）。
    submit_elapsed: Duration,
    /// 参与提交计时的次数，用于把累计耗时换算成单帧平均值。
    submit_count: u64,
    /// 累计取编码输出的耗时。
    poll_elapsed: Duration,
    /// 累计 `pump()` 整体耗时（抓帧 + 转换 + 提交 + 取码流）。
    pump_elapsed: Duration,
    /// 累计把编码后的帧写进网络传输的耗时。
    send_elapsed: Duration,
    /// 已完成发送尝试的帧数。
    send_frames: u64,
    /// 上一次 `pump()` 的起始时刻，用于统计真实节拍间隔。
    last_pump_started: Instant,
    /// 相邻 `pump()` 起始时刻的累计间隔。
    tick_elapsed: Duration,
    /// 已统计的节拍间隔数量。
    tick_count: u64,
    /// 一拍内累计睡眠耗时。
    sleep_elapsed: Duration,
    /// 已统计的睡眠次数。
    sleep_calls: u64,
    /// 上一次打统计时的 pump 次数，用来算真实调度帧率。
    last_pump_calls: u64,
    /// 上一次打统计时的发送帧数，用来算真实发送帧率。
    last_send_frames: u64,
    /// 上一次打统计时的采集累计耗时；各阶段统一用「当前累计 - 基准」算窗口值。
    /// 累计平均值会被历史高负载段永久稀释，只有窗口值才能反映当前瓶颈。
    last_capture_elapsed: Duration,
    /// 上一次打统计时的转换累计耗时。
    last_convert_elapsed: Duration,
    /// 上一次打统计时的提交累计耗时。
    last_submit_elapsed: Duration,
    /// 上一次打统计时的提交次数。
    last_submit_count: u64,
    /// 上一次打统计时的取码流累计耗时。
    last_poll_elapsed: Duration,
    /// 上一次打统计时的整拍累计耗时。
    last_pump_elapsed: Duration,
    /// 上一次打统计时的发送累计耗时。
    last_send_elapsed: Duration,
    /// 上一次打统计时的节拍累计间隔。
    last_tick_elapsed: Duration,
    /// 上一次打统计时的节拍计数。
    last_tick_count: u64,
    /// 上一次打统计时的睡眠累计耗时。
    last_sleep_elapsed: Duration,
    /// 上一次打统计时的睡眠次数。
    last_sleep_calls: u64,
    /// 上一次打统计时的 GPU→CPU 回读累计耗时。
    last_copy_back_elapsed: Duration,
    /// 上一次打统计时的回读帧数。
    last_copy_back_frames: u64,
    /// 上一次打统计时的抓帧成功计数。
    last_captured_frames: u64,
    /// 上一拍看到的传输层发送失败累计数；与 `transport_send_failure_delta` 配对。
    transport_send_failures: u64,
    /// 上一拍新增的发送失败数据报数，作为编码前背压判据。
    transport_send_failure_delta: u64,
    /// 因背压跳过抓帧/提交的拍数，统计日志用。
    backpressure_skips: u64,
    /// 连续背压的起点时刻（微秒，相对推流起点）；`None` 表示当前无背压。
    backpressure_since_us: Option<u64>,
    /// 是否有一个关键帧请求尚未见到编码器产出 IDR。
    ///
    /// 关键帧在途时必须放行提交，否则接收端永远等不到恢复参考链的 IDR，
    /// 画面会一直停在花屏或黑屏状态。
    keyframe_requested: bool,
    /// 关键帧请求的发起时刻（微秒）；超时后清除 `keyframe_requested`。
    keyframe_requested_at_us: Option<u64>,
    /// 当前编码码率，单位 bit/s；自适应评估只改这个值对应的编码器配置。
    current_bitrate_bps: u32,
    /// 上一次码率评估时刻；每 `BITRATE_EVAL_INTERVAL` 评估一次。
    last_bitrate_eval: Instant,
    /// 上一次码率评估时的传输层发送失败累计数，用于算窗口增量。
    last_bitrate_send_failures: u64,
    /// 上一次码率评估时的队列丢帧累计数，用于算窗口增量。
    last_bitrate_dropped_frames: u64,
    /// 上一次码率评估时的背压跳过累计拍数，用于算窗口增量。
    last_bitrate_skips: u64,
    /// 连续「干净窗口」计数：无发送失败、无队列丢帧、无背压跳过。
    bitrate_clean_windows: u8,
    /// 当前是否有可用的传输层压力测点（UDP 通道在运行）。
    ///
    /// TCP/2590 回调路径没有发送失败计数，无法区分「链路空闲」与
    /// 「根本没有测点」；没有测点时必须关闭自适应，否则会盲目升到上限。
    transport_signal_available: bool,
    /// 当前自适应分辨率档位；只对 DXGI 采集生效。
    current_resolution_tier: ResolutionTier,
    /// 用户主动指定的最大输出高度（像素，例如 1080 或 720）；`None` 表示原生分辨率。
    max_output_height: Option<u32>,
    /// 当前采集的目标显示器下标（0=主屏，1..N=副屏）。
    monitor_index: u8,
    /// 上一次分辨率评估时刻；与码率评估共用同一个 2 秒节拍。
    last_resolution_eval: Instant,
    /// 连续「干净窗口」计数，升分辨率需要攒够 6 个。
    resolution_clean_windows: u8,
    /// 上一次自适应**升档**重建完成的时刻（升码率或升分辨率）。
    ///
    /// 编码器每次重建都要重新预热并强制一个原生分辨率 IDR；两次升档之间
    /// 至少隔 `ENCODER_REBUILD_MIN_INTERVAL`，避免把编码器一直按在预热态。
    last_adaptive_rebuild_at: Instant,
    /// 上一次自适应评估时的 `emitted_packets`，用来算窗口内真实出帧量。
    ///
    /// 不复用 `last_emitted_packets`：那是 5 秒统计日志的基准，两者节拍
    /// 不同，混用会让吞吐判据读到跨窗口的差值。
    last_adaptation_emitted_packets: u64,
    /// 上一次自适应评估时的抓帧成功累计数，用来判断画面是否有持续更新。
    last_adaptation_captured_frames: u64,
    /// 上一次自适应评估时的无变化返回累计数。
    last_adaptation_no_change_calls: u64,
    /// 连续「画面活跃但编码吞吐低于目标 80%」的窗口数。
    throughput_limited_windows: u8,
    /// 编码吞吐降档后允许自动升回的最高档位；避免在产能上限附近来回震荡。
    throughput_resolution_cap: Option<ResolutionTier>,
}

/// 一个码率评估窗口内的压力指标。
///
/// 全部取累计计数在窗口内的差值，避免长时间运行后早期数据稀释当前趋势。
#[derive(Debug, Clone, Copy, Default)]
struct BitrateWindow {
    /// 窗口内 UDP 发送失败的数据报数。
    send_failures: u64,
    /// 窗口内因队列满被丢弃的帧数。
    dropped_frames: u64,
    /// 窗口内因链路背压跳过提交的拍数。
    backpressure_skips: u64,
}

impl BitrateWindow {
    /// 是否有明确压力：任意发送失败达到背压阈值、队列丢帧或背压跳过。
    ///
    /// 只数「已经丢东西」的信号，不把轻微失败当成压力，避免码率
    /// 因为单个数据报抖动就下调。
    fn is_pressured(&self) -> bool {
        self.backpressure_skips > 0
            || self.dropped_frames > 0
            || self.send_failures >= SEND_FAILURE_BACKPRESSURE_DATAGRAMS
    }

    /// 是否为干净窗口：完全没有发送失败，也没有丢帧/背压跳过。
    fn is_clean(&self) -> bool {
        self.send_failures == 0 && self.dropped_frames == 0 && self.backpressure_skips == 0
    }
}

/// 按编码后端挑选静帧复送帧数上限，单位帧。
///
/// AMF 驱动对重复画面更宽容、内部缓冲更深，沿用 rustdesk `(H264, Amf)`
/// 平衡档的 170 帧；其余后端沿用 H.264 平衡档的 60 帧。抽成纯函数是为了
/// 让分档逻辑能在不创建 DXGI 设备的情况下单测。
fn repeat_limit_for_encoder(is_amf: bool) -> u32 {
    if is_amf { AMF_REPEAT_LIMIT } else { H264_REPEAT_LIMIT }
}

/// 按当前编码后端重新设定复送上限，并清空复送窗口状态。
///
/// 编码器重建后后端可能从 AMF 换成非 AMF（或反过来），窗口额度必须
/// 跟着换档；否则会沿用旧后端的 60/170 上限。做成自由函数是为了在
/// `match &mut self.capture` 分支里只借用 `static_refresh` 字段，
/// 不触发对 `self` 的二次可变借用。
fn reset_static_refresh_for_encoder(pacer: &mut StaticRefreshPacer, is_amf: bool) {
    pacer.set_repeat_limit(repeat_limit_for_encoder(is_amf));
    pacer.reset();
}

impl ScreenStreamer {
    /// 创建完整管道（使用默认帧率）：采集器 → 转换器 → 编码器。
    ///
    /// 首帧立即请求 IDR，避免打开页面后先收到一串无法解码的 P 帧。
    pub fn new() -> Result<Self, ScreenStreamError> {
        Self::new_with_fps(DEFAULT_FPS)
    }

    /// 按指定目标帧率创建完整管道：确保 MFT 帧率、样本时长与码控预算与推流节拍一致。
    pub fn new_with_fps(target_fps: u32) -> Result<Self, ScreenStreamError> {
        Self::new_with_options(target_fps, None)
    }

    /// 按指定目标帧率与最大输出高度创建完整管道（默认主屏 0）。
    pub fn new_with_options(
        target_fps: u32,
        max_output_height: Option<u32>,
    ) -> Result<Self, ScreenStreamError> {
        Self::new_with_monitor(target_fps, max_output_height, 0)
    }

    /// 按指定目标帧率、最大输出高度与显示器下标创建完整管道。
    pub fn new_with_monitor(
        target_fps: u32,
        max_output_height: Option<u32>,
        monitor_index: u8,
    ) -> Result<Self, ScreenStreamError> {
        let target_fps = target_fps.max(1);
        // 先试 DXGI；虚拟机 / Basic Display Adapter 会自动落到 GDI 兜底。
        let capture = create_capture_backend(usize::from(monitor_index))?;
        let actual_monitor_index = capture.monitor_index();
        crate::dispatch::input::set_active_monitor_rect(capture.desktop_rect());
        let (converter, mut encoder) =
            build_components(&capture, false, true, target_fps, max_output_height)?;
        encoder.request_keyframe();

        info!(
            width = converter.width(),
            height = converter.height(),
            target_fps,
            max_output_height = ?max_output_height,
            monitor_index = actual_monitor_index,
            monitor_count = capture.monitor_count(),
            capture = capture.kind(),
            converter = converter.kind(),
            hardware = encoder.is_hardware(),
            zero_copy = encoder.is_zero_copy_hardware(),
            encoder = encoder.encoder_name(),
            "屏幕流管道已创建"
        );

        // 复送上限按编码后端分档；先建好节拍器再整体移动进结构体。
        let static_refresh =
            StaticRefreshPacer::with_repeat_limit(repeat_limit_for_encoder(encoder.is_amf()));
        let initial_bitrate_bps =
            recommended_bitrate_bps(converter.width(), converter.height(), target_fps);

        let now = Instant::now();
        let initial_pool_growth_at =
            (converter.slot_count() > INITIAL_OUTPUT_SLOT_COUNT).then_some(now);
        Ok(Self {
            capture,
            converter,
            encoder,
            force_cpu_input_hardware: false,
            queue: ScreenFrameQueue::new(),
            throttle: ScreenKeyframeThrottle::default(),
            frame_seq: 0,
            started: now,
            last_stats: now,
            submitted_frames: 0,
            emitted_packets: 0,
            last_emitted_packets: 0,
            pump_calls: 0,
            input_ready_calls: 0,
            captured_frames: 0,
            no_change_calls: 0,
            submit_rejected: 0,
            last_slot: None,
            slot_last_submit_serial: Vec::new(),
            zero_copy_slot_busy_since: None,
            zero_copy_retry_at: None,
            zero_copy_retry_attempts: 0,
            zero_copy_recovered_at: None,
            last_pool_growth_at: initial_pool_growth_at,
            static_refresh,
            target_fps,
            // 目标帧间隔按初始化帧率给值，主循环每轮也会通过 `set_target_interval` 同步。
            target_interval: Duration::from_micros(1_000_000 / u64::from(target_fps)),
            pending_submit: None,
            last_output_at: now,
            idle_reused: 0,
            rebuild_backoff: RebuildBackoff::with_defaults(),
            last_dxgi_fallback_at: None,
            session_watch: SessionWatch::new(),
            pending_resume_rebuild: false,
            last_resume_rebuild_at: None,
            last_device_lost_rebuild_at: None,
            capture_elapsed: Duration::ZERO,
            convert_elapsed: Duration::ZERO,
            submit_elapsed: Duration::ZERO,
            submit_count: 0,
            poll_elapsed: Duration::ZERO,
            pump_elapsed: Duration::ZERO,
            send_elapsed: Duration::ZERO,
            send_frames: 0,
            last_pump_started: now,
            tick_elapsed: Duration::ZERO,
            tick_count: 0,
            sleep_elapsed: Duration::ZERO,
            sleep_calls: 0,
            last_pump_calls: 0,
            last_send_frames: 0,
            last_capture_elapsed: Duration::ZERO,
            last_convert_elapsed: Duration::ZERO,
            last_submit_elapsed: Duration::ZERO,
            last_submit_count: 0,
            last_poll_elapsed: Duration::ZERO,
            last_pump_elapsed: Duration::ZERO,
            last_send_elapsed: Duration::ZERO,
            last_tick_elapsed: Duration::ZERO,
            last_tick_count: 0,
            last_sleep_elapsed: Duration::ZERO,
            last_sleep_calls: 0,
            last_copy_back_elapsed: Duration::ZERO,
            last_copy_back_frames: 0,
            last_captured_frames: 0,
            transport_send_failures: 0,
            transport_send_failure_delta: 0,
            backpressure_skips: 0,
            backpressure_since_us: None,
            // 首帧已经请求 IDR，视为在途，第一次提交不会被背压判据拦下。
            keyframe_requested: true,
            keyframe_requested_at_us: Some(0),
            current_bitrate_bps: initial_bitrate_bps,
            last_bitrate_eval: now,
            last_bitrate_send_failures: 0,
            last_bitrate_dropped_frames: 0,
            last_bitrate_skips: 0,
            bitrate_clean_windows: 0,
            // 首拍还没有收到 UDP 压力信号；`note_transport_pressure` 会刷新。
            transport_signal_available: false,
            // 自适应分辨率从原生档位起步，第一次评估至少在 2 秒之后。
            current_resolution_tier: ResolutionTier::Native,
            max_output_height,
            monitor_index: actual_monitor_index,
            last_resolution_eval: now,
            resolution_clean_windows: 0,
            // 启动时编码器刚建好，按「刚重建过」处理，先给足预热时间。
            last_adaptive_rebuild_at: now,
            last_adaptation_emitted_packets: 0,
            last_adaptation_captured_frames: 0,
            last_adaptation_no_change_calls: 0,
            throughput_limited_windows: 0,
            throughput_resolution_cap: None,
        })
    }

    /// 设置主循环当前的目标帧间隔；静帧复送按同一节拍推进。
    ///
    /// 传零值视为调用方尚未算好帧率，回退到默认帧率，避免复送间隔
    /// 变成 0 后每拍都提交。
    pub fn set_target_interval(&mut self, interval: Duration) {
        self.target_interval = if interval.is_zero() {
            Duration::from_micros(1_000_000 / u64::from(self.target_fps.max(1)))
        } else {
            interval
        };
    }

    /// 运行中热切换目标帧率：同步更新节拍间隔并按新帧率重建编码器（保留采集器与帧序号）。
    pub fn set_target_fps(&mut self, fps: u32) -> Result<(), ScreenStreamError> {
        let fps = fps.max(1);
        if self.target_fps == fps {
            return Ok(());
        }
        let previous_fps = self.target_fps;
        self.target_fps = fps;
        self.target_interval = Duration::from_micros(1_000_000 / u64::from(fps));
        let next_bitrate =
            recommended_bitrate_bps(self.converter.width(), self.converter.height(), fps);
        if let Err(error) = self.rebuild_encoder_at_bitrate(next_bitrate) {
            self.target_fps = previous_fps;
            self.target_interval = Duration::from_micros(1_000_000 / u64::from(previous_fps));
            return Err(error);
        }
        self.throughput_resolution_cap = None;
        self.throughput_limited_windows = 0;
        info!(
            previous_fps,
            target_fps = fps,
            bitrate_bps = next_bitrate,
            "屏幕流目标帧率已动态切换"
        );
        Ok(())
    }

    /// 当前生效的目标帧率，单位 fps。
    pub fn target_fps(&self) -> u32 {
        self.target_fps
    }

    /// 推进一次采集/编码，返回本次可以发送的帧（按序号从旧到新）。
    ///
    /// `acquire_wait_ms` 是这一拍抓帧最多阻塞的毫秒数，由调用方按目标帧率
    /// 给出，内部截断到 [`MAX_ACQUIRE_WAIT_MS`]；传 0 表示只取已就绪帧。
    /// 调用方拿到空列表是正常情况：桌面静止、编码器还没吐出码流、
    /// 或正处在背压状态。
    pub fn pump(&mut self, acquire_wait_ms: u32) -> Result<Vec<ScreenFrame>, ScreenStreamError> {
        // 等待上限只在这里统一夹紧，采集后端不重复判断。
        let acquire_wait_ms = acquire_wait_ms.min(MAX_ACQUIRE_WAIT_MS);
        let pump_started = Instant::now();
        if self.pump_calls > 0 {
            self.tick_elapsed += pump_started.saturating_duration_since(self.last_pump_started);
            self.tick_count = self.tick_count.saturating_add(1);
        }
        self.last_pump_started = pump_started;
        let now_us = self.started.elapsed().as_micros() as u64;

        // 会话恢复看门狗：WGC 在 RDP 断开/切回后不会自愈。
        // 2026-10-24 实测：会话从 `Disc` 切回 console 后 `captured_frames`
        // 永久停在 485，编码器只能反复重发最后一帧。这里按 WTS 状态跃迁
        // 触发整条管道重建；重建失败则按固定间隔重试。
        match self.session_watch.poll() {
            SessionTransition::Resumed => {
                info!("桌面会话已恢复，准备重建采集管线");
                self.pending_resume_rebuild = true;
            }
            SessionTransition::Suspended => {
                warn!("桌面会话已断开，暂停抓帧并清空待发队列");
                self.queue = ScreenFrameQueue::new();
            }
            SessionTransition::None => {}
        }

        if self.pending_resume_rebuild && self.session_watch.is_active() {
            let retry_due = self
                .last_resume_rebuild_at
                .map(|at| at.elapsed() >= RESUME_REBUILD_RETRY_INTERVAL)
                .unwrap_or(true);
            if retry_due {
                self.last_resume_rebuild_at = Some(Instant::now());
                match self.rebuild_pipeline(false) {
                    Ok(()) => {
                        self.pending_resume_rebuild = false;
                        self.last_resume_rebuild_at = None;
                        info!(capture = self.capture.kind(), "桌面会话恢复，采集管线已重建");
                    }
                    Err(error) => {
                        warn!(error = %error, "桌面会话恢复后重建采集管线失败，稍后重试");
                    }
                }
            }
        }

        // 非活动会话没有桌面可采：直接返回，既不空转，也不持续重发旧帧。
        if !self.session_watch.is_active() {
            return Ok(Vec::new());
        }

        // 零拷贝自动降级到点后尝试恢复直通；恢复后的稳定窗口清零退避；
        // 输出纹理池按需扩容后若长期空闲，回收尾部多余纹理。
        self.maybe_retry_zero_copy()?;
        self.reset_zero_copy_retry_backoff_if_stable();
        self.maybe_shrink_nv12_pool();

        // 自适应码率与分辨率：根据上一个窗口的发送失败/丢帧/背压情况
        // 先决定是否降分辨率，再决定是否升降码率。码率与分辨率都只能在
        // 编码器/转换器创建时写入，所以真正变更时走「重建对应组件」，
        // 而不是每拍调参。
        self.evaluate_adaptation_if_due();

        // 周期兜底：接收端可能因为丢包长期缺少参考帧，每 5 秒补一个 IDR。
        if self.throttle.request(now_us, ScreenKeyframeCause::PeriodicFallback) {
            self.encoder.request_keyframe();
            // 请求已经交给编码器，清掉节流的「在途」标志，5 秒后才能再次兜底。
            self.throttle.take();
            self.keyframe_requested = true;
            self.keyframe_requested_at_us = Some(now_us);
        }

        // 编码器忙时不要抓新帧：抓了也必须丢掉，只会白占一次 GPU 复制。
        self.pump_calls = self.pump_calls.saturating_add(1);

        // 硬件卡死 / 零拷贝脏包看门狗：
        // - 若当前是 D3D11 显存零拷贝直通，先降级到 NV12 CPU 回读硬件编码（仍保 GPU 加速）；
        // - 若已经是回读硬件编码仍无输出，再退回纯软件编码兜底。
        let zero_copy_garbage = self.encoder.is_zero_copy_hardware()
            && zero_copy_garbage_should_fallback(
                self.emitted_packets,
                self.encoder.garbage_outputs(),
                self.encoder.consecutive_garbage_outputs(),
            );
        let zero_copy_slot_stalled = self.encoder.is_zero_copy_hardware()
            && slot_wait_timed_out(
                self.zero_copy_slot_busy_since,
                Instant::now(),
                ZERO_COPY_SLOT_STALL_TIMEOUT,
            );
        let hardware_stalled = self.encoder.is_hardware()
            && self.submitted_frames > 0
            && self.emitted_packets == 0
            && self.last_output_at.elapsed() >= HARDWARE_STALL_TIMEOUT;
        if zero_copy_garbage || zero_copy_slot_stalled || hardware_stalled {
            if self.encoder.is_zero_copy_hardware() {
                warn!(
                    encoder = self.encoder.encoder_name(),
                    submitted = self.submitted_frames,
                    garbage = self.encoder.garbage_outputs(),
                    consecutive_garbage = self.encoder.consecutive_garbage_outputs(),
                    slot_stalled = zero_copy_slot_stalled,
                    "硬件零拷贝直通脏包或槽位超时，自动回退到 NV12 回读硬件编码"
                );
                self.submitted_frames = 0;
                self.schedule_zero_copy_retry();
                if let Err(error) = self.rebuild_pipeline_components(false) {
                    warn!(
                        error = %error,
                        "零拷贝降级重建组件失败，尝试重建整条图形管线"
                    );
                    if let Err(rebuild_error) = self.rebuild_pipeline(false) {
                        warn!(
                            error = %rebuild_error,
                            "整条图形管线重建失败，稍后按设备恢复节拍重试"
                        );
                        self.last_device_lost_rebuild_at = Some(Instant::now());
                    }
                }
            } else {
                warn!(
                    encoder = self.encoder.encoder_name(),
                    submitted = self.submitted_frames,
                    timeout_secs = HARDWARE_STALL_TIMEOUT.as_secs(),
                    "硬件编码器长时间无输出，切换到软件编码"
                );
                self.rebuild_pipeline(true)?;
                self.clear_zero_copy_retry();
            }
        }

        // 关键帧请求超时保护：编码器若忽略请求，必须放行背压丢帧，
        // 否则链路已饱和时还会持续抓帧，白白消耗 CPU/GPU。
        if let Some(requested_at) = self.keyframe_requested_at_us
            && now_us.saturating_sub(requested_at) >= KEYFRAME_REQUEST_TIMEOUT_US
        {
            self.keyframe_requested = false;
            self.keyframe_requested_at_us = None;
        }

        // 编码前背压判断：上一拍有足够多的数据报发送失败，说明内核发送队列
        // 与链路都已饱和，继续抓帧只会产出一批注定在发送阶段丢掉的帧。
        let skip_submit =
            Self::should_skip_submit(self.transport_send_failure_delta, self.keyframe_requested);
        if skip_submit {
            self.backpressure_skips = self.backpressure_skips.saturating_add(1);
            let since = *self.backpressure_since_us.get_or_insert(now_us);
            // 持续背压时补一个 IDR：链路一旦恢复，接收端能立刻重建参考链，
            // 不用等 5 秒周期兜底。请求成功才清起点，失败下一拍继续等。
            if now_us.saturating_sub(since) >= BACKPRESSURE_MAX_SKIP_US
                && self.throttle.request(now_us, ScreenKeyframeCause::PeriodicFallback)
            {
                self.encoder.request_keyframe();
                self.throttle.take();
                self.keyframe_requested = true;
                self.keyframe_requested_at_us = Some(now_us);
                self.backpressure_since_us = None;
            }
        } else {
            self.backpressure_since_us = None;
        }

        // 先排空异步编码器在上一拍睡眠期间已就绪的事件（METransformHaveOutput /
        // METransformNeedInput）：否则硬件 MFT 在上一拍刚送完帧时还没吐出 NeedInput，
        // 本拍若不先 poll 就检查 needs_input()，必然跳过送帧，导致 30 fps 被腰斩到 15 fps。
        let pre_poll_start = Instant::now();
        let mut packets = self.encoder.poll(Duration::ZERO)?;
        self.poll_elapsed += pre_poll_start.elapsed();
        if !packets.is_empty() {
            self.last_output_at = Instant::now();
            // 上一拍异步提交的复送帧延迟到本拍 pre-poll 才产出码流时，按有输出补结算。
            self.settle_pending_submit(pump_started, packets.len() as u64);
        } else if self.pending_submit.is_some() {
            // 经过一整拍睡眠仍无输出，按无输出结算并释放槽位。
            self.settle_pending_submit(pump_started, 0);
        }

        // 先记下提交前的码流计数，`poll` 之后用差值判断这一拍到底有没有
        // 产出数据；驱动可能把重复画面直接吞掉。
        let packets_before = self.encoder.packets_emitted();
        if self.encoder.needs_input() && !skip_submit {
            self.input_ready_calls = self.input_ready_calls.saturating_add(1);
            if let Err(error) = self.submit_one_frame(acquire_wait_ms) {
                // 提交链路已经出错，本拍不会再有 poll；仍要结算节拍器，
                // 否则「已放行未结算」的状态会让复送窗口无法推进。
                self.settle_pending_submit(pump_started, 0);
                if error.is_device_lost() {
                    self.handle_device_lost()?;
                    return Ok(Vec::new());
                }
                return Err(error);
            }
        }

        let poll_start = Instant::now();
        let poll_result = self.encoder.poll(Duration::ZERO);
        self.poll_elapsed += poll_start.elapsed();
        if poll_result.is_err() {
            // 取码流失败同样不会推进复送窗口，按「无输出」结算后上抛。
            self.settle_pending_submit(pump_started, 0);
        }
        let post_packets = poll_result?;
        // 本拍新增的码流段数：同步软件编码器当拍即出包；异步硬件编码器的复送帧允许
        // 留到下一拍 pre-poll 再结算（Real 帧当拍结算，防止静止桌面死锁）。
        let emitted_delta = self.encoder.packets_emitted().saturating_sub(packets_before);
        if emitted_delta > 0
            || !self.encoder.is_hardware()
            || !matches!(self.pending_submit, Some(PendingSubmit::Repeat { accepted: true }))
        {
            self.settle_pending_submit(pump_started, emitted_delta);
        }
        packets.extend(post_packets);
        // 有输出就刷新看门狗基准；硬件真正工作时不会误判。
        if !packets.is_empty() {
            self.last_output_at = Instant::now();
        }
        let is_hardware = self.encoder.is_hardware();
        for packet in packets {
            // 编码器吐出关键帧，说明请求已兑现；背压判据恢复生效。
            if packet.keyframe {
                self.keyframe_requested = false;
                self.keyframe_requested_at_us = None;
            }
            let frame = packet_to_screen_frame(self.frame_seq, now_us, packet, is_hardware);
            self.frame_seq = self.frame_seq.wrapping_add(1);
            self.emitted_packets = self.emitted_packets.saturating_add(1);

            let outcome = self.queue.push(frame);
            if outcome.dropped_frame() {
                // 队列溢出说明发送端跟不上；参考链已断，必须补 IDR。
                if self.throttle.request(now_us, ScreenKeyframeCause::FrameLoss) {
                    self.encoder.request_keyframe();
                    self.throttle.take();
                    self.keyframe_requested = true;
                    self.keyframe_requested_at_us = Some(now_us);
                }
            }
        }

        let mut ready = Vec::new();
        while let Some(frame) = self.queue.pop() {
            ready.push(frame);
        }

        self.log_stats_if_due();
        Ok(ready)
    }

    /// 结算上一拍提交给编码器的帧，把结果记到静帧复送节拍器上。
    ///
    /// - 真实帧被编码器接收：立即打开复送窗口（异步编码的首拍输出晚到属正常，
    ///   不能据此判失败，否则静止桌面会死锁）；
    /// - 真实帧被背压丢弃：不改节拍器状态，下一拍照常抓新帧；
    /// - 复送帧被接收且有输出：累计一次成功复送；
    /// - 复送帧被接收但无输出 / 被背压丢弃：计入无输出与失败熔断。
    fn settle_pending_submit(&mut self, at: Instant, emitted_delta: u64) {
        let Some(pending) = self.pending_submit.take() else {
            return;
        };
        let produced_output = emitted_delta > 0;
        match pending {
            PendingSubmit::Real { accepted } => {
                if accepted {
                    // 硬件 MFT 是异步的：`SubmitInputBuffer` 收下样本只代表纹理
                    // 已被接管、参考帧已建立，首拍 `poll` 常常拿不到码流。若用
                    // `produced_output` 判定成功，静止桌面下 `source_ready` 会永远
                    // 为 false，后续复送全部被拒，形成死锁。真卡死由
                    // `HARDWARE_STALL_TIMEOUT`（5 秒）兜底，这里按成功结算。
                    self.static_refresh.on_frame_encoded(at, true);
                }
            }
            PendingSubmit::Repeat { accepted } => {
                if accepted {
                    if produced_output {
                        self.static_refresh.on_repeat_output(at);
                    } else {
                        self.static_refresh.on_repeat_no_output(at);
                    }
                } else {
                    self.static_refresh.on_repeat_failure(at);
                }
            }
        }
    }

    /// 抓一帧并提交给编码器。
    ///
    /// `wait_ms` 只影响 DXGI/WGC 的等待；GDI 的 BitBlt 天然同步返回。
    /// DXGI 分支无论成功失败都保证释放帧；GDI 分支没有「持有帧」的概念，
    /// 每拍抓一张新位图、上传后走同一条转换与编码链路。
    fn submit_one_frame(&mut self, wait_ms: u32) -> Result<(), ScreenStreamError> {
        // 设备丢失后处于退避期：不要继续在已暂停的 D3D 设备上抓帧，按节拍重试整链重建。
        if self.last_device_lost_rebuild_at.is_some() {
            return self.handle_device_lost();
        }
        // 时间戳必须在借用采集后端之前取，避免同一作用域里同时可变借 self。
        let timestamp_100ns = self.elapsed_100ns();

        // 零拷贝硬件路径：下一次要写的纹理如果仍被异步编码器持有，先尝试按需
        // 扩容一张新纹理；达到池上限仍无可用槽位时才丢弃本拍等待。
        let mut zero_copy_slot_busy =
            self.encoder.is_zero_copy_hardware() && !self.can_reuse_next_slot();
        if zero_copy_slot_busy
            && let Some(new_slot) =
                self.converter.grow_slot().map_err(ScreenStreamError::Convert)?
        {
            debug!(new_slot, slots = self.converter.slot_count(), "零拷贝输出纹理池按需扩容");
            self.last_pool_growth_at = Some(Instant::now());
            zero_copy_slot_busy = false;
        }
        if zero_copy_slot_busy {
            // 记录等待起点；持续推进说明编码器还在正常消费，卡死时由看门狗按超时降级。
            self.zero_copy_slot_busy_since.get_or_insert_with(Instant::now);
        } else {
            self.zero_copy_slot_busy_since = None;
        }

        match &mut self.capture {
            CaptureBackend::Dxgi(capture) => {
                // 重绑失败后 `duplication` 为空，后续每拍都会返回
                // `SessionUnavailable`。这属于可恢复的桌面会话状态，必须继续走
                // 2/4/8/16/30 秒退避；若直接上抛，上层会在约 1 秒内累计 30 次
                // 失败并永久停流，锁屏或 RDP 断开后就再也收不到画面。
                let outcome = match capture.acquire_with_timeout(wait_ms) {
                    Ok(outcome) => outcome,
                    Err(DxgiCaptureError::SessionUnavailable) => {
                        return self.handle_access_lost();
                    }
                    Err(error) if error.is_device_lost() => {
                        return self.handle_device_lost();
                    }
                    Err(error) => return Err(ScreenStreamError::Capture(error)),
                };
                let captured = match outcome {
                    CaptureOutcome::Frame(frame) => {
                        self.captured_frames = self.captured_frames.saturating_add(1);
                        // 真正抓到画面才算恢复，重绑成功本身不能清零退避。
                        self.rebuild_backoff.record_success();
                        frame
                    }
                    CaptureOutcome::NoChange => {
                        self.no_change_calls = self.no_change_calls.saturating_add(1);
                        // 能正常返回「无变化」说明复制会话是活的，同样算恢复。
                        self.rebuild_backoff.record_success();
                        // 桌面没变化：复用上一张画面，避免编码器和接收端一起「冻住」。
                        return self.submit_idle_frame();
                    }
                    CaptureOutcome::AccessLost => {
                        // 锁屏、改分辨率、UAC 切换都会走到这里。绝不能每拍重建：
                        // 短时间反复创建设备会让驱动累积显存，最终整机内存耗尽。
                        return self.handle_access_lost();
                    }
                };

                // 零拷贝硬件路径：下一次要写的纹理数组层如果仍被异步编码器持有，
                // 先释放这帧并丢弃本拍，等编码器产出完成再覆盖，避免读到半张画面/垃圾。
                if zero_copy_slot_busy {
                    if let Err(error) = capture.release() {
                        if error.is_device_lost() {
                            return self.handle_device_lost();
                        }
                        return Err(ScreenStreamError::Capture(error));
                    }
                    self.submit_rejected = self.submit_rejected.saturating_add(1);
                    debug!(
                        next_slot = self.converter.next_slot_index(),
                        submitted = self.encoder.frames_submitted(),
                        completed = self.encoder.completed_frames(),
                        "零拷贝纹理层仍被编码器持有，丢弃当前帧"
                    );
                    return Ok(());
                }

                let converted = self.converter.convert_texture(captured.texture());

                // DXGI 规定拿到帧后必须 ReleaseFrame，否则下一次抓帧会一直失败。
                if let Err(error) = capture.release() {
                    if error.is_device_lost() {
                        return self.handle_device_lost();
                    }
                    return Err(ScreenStreamError::Capture(error));
                }

                let slot = match converted {
                    Ok(slot) => slot,
                    Err(error) if error.is_device_lost() => return self.handle_device_lost(),
                    Err(error) => return Err(error),
                };
                // 新画面到达：清零复送窗口，等这张纹理编码成功后重新开窗。
                self.static_refresh.on_new_frame();
                self.last_slot = Some(slot);
                self.submit_slot(slot, timestamp_100ns, SubmitKind::Real)
            }
            CaptureBackend::Wgc(backend) => {
                // 分辨率变化后 WGC 会重建帧池与会话；CPU 转换器和编码器都绑定
                // 固定尺寸，必须跟着重建，否则会把错误长度的帧送进编码器。
                let changed = backend.capture.sync_geometry()?;
                if changed {
                    let width = backend.capture.width();
                    let height = backend.capture.height();
                    Self::rebuild_wgc_components(
                        backend,
                        &mut self.encoder,
                        width,
                        height,
                        self.target_fps,
                    )?;
                    // 重建后编码器是软件路径，但仍显式重置节拍器，保证窗口额度与
                    // 复送计数从干净状态起步。
                    reset_static_refresh_for_encoder(
                        &mut self.static_refresh,
                        self.encoder.is_amf(),
                    );
                    info!(width, height, "WGC 采集几何变化，CPU 转换器与软件编码器已重建");
                }

                let capture_start = Instant::now();
                let outcome = backend.capture.capture(wait_ms)?;
                self.capture_elapsed += capture_start.elapsed();

                match outcome {
                    WgcOutcome::Frame(frame) => {
                        let convert_start = Instant::now();
                        // 直接写进后端自己的 last_nv12，省掉每帧一次 1.5 MB 拷贝。
                        backend
                            .cpu_converter
                            .convert_into(frame.pixels(), &mut backend.last_nv12)
                            .map_err(ScreenStreamError::CpuConvert)?;
                        self.convert_elapsed += convert_start.elapsed();

                        let submit_start = Instant::now();
                        let accepted = self
                            .encoder
                            .try_submit_nv12(&backend.last_nv12, timestamp_100ns)
                            .map_err(ScreenStreamError::Submit)?;
                        self.submit_elapsed += submit_start.elapsed();
                        self.submit_count = self.submit_count.saturating_add(1);

                        self.captured_frames = self.captured_frames.saturating_add(1);
                        self.rebuild_backoff.record_success();
                        // 新画面到达：清零复送窗口，等这张纹理编码成功后重新开窗。
                        self.static_refresh.on_new_frame();
                        self.pending_submit = Some(PendingSubmit::Real { accepted });
                        if accepted {
                            self.submitted_frames = self.submitted_frames.saturating_add(1);
                            Ok(())
                        } else {
                            self.submit_rejected = self.submit_rejected.saturating_add(1);
                            debug!("WGC 路径编码器背压，丢弃当前帧");
                            Ok(())
                        }
                    }
                    WgcOutcome::NoChange => {
                        // 桌面静止时 WGC 不产生新帧，这不是错误。按 rustdesk
                        // static_refresh 的窗口补送上一帧，避免接收端「冻住」。
                        self.no_change_calls = self.no_change_calls.saturating_add(1);
                        self.rebuild_backoff.record_success();
                        if !self.static_refresh.should_repeat(Instant::now(), self.target_interval)
                        {
                            return Ok(());
                        }
                        let submit_start = Instant::now();
                        let accepted = self
                            .encoder
                            .try_submit_nv12(&backend.last_nv12, timestamp_100ns)
                            .map_err(ScreenStreamError::Submit)?;
                        self.submit_elapsed += submit_start.elapsed();
                        self.submit_count = self.submit_count.saturating_add(1);
                        self.idle_reused = self.idle_reused.saturating_add(1);
                        self.pending_submit = Some(PendingSubmit::Repeat { accepted });
                        if accepted {
                            self.submitted_frames = self.submitted_frames.saturating_add(1);
                        } else {
                            self.submit_rejected = self.submit_rejected.saturating_add(1);
                        }
                        Ok(())
                    }
                }
            }
            CaptureBackend::Gdi(backend) => {
                // 分辨率变化后采集器会自己重建位图；CPU 转换器和编码器都绑定
                // 固定尺寸，必须跟着重建，否则会把错误长度的帧送进编码器。
                let changed = backend.capture.sync_geometry()?;
                if changed {
                    let width = backend.capture.width();
                    let height = backend.capture.height();
                    Self::rebuild_gdi_components(
                        backend,
                        &mut self.encoder,
                        width,
                        height,
                        self.target_fps,
                    )?;
                    reset_static_refresh_for_encoder(
                        &mut self.static_refresh,
                        self.encoder.is_amf(),
                    );
                    info!(width, height, "GDI 采集几何变化，CPU 转换器与软件编码器已重建");
                }

                let capture_start = Instant::now();
                let frame = backend.capture.capture()?;
                self.capture_elapsed += capture_start.elapsed();

                let convert_start = Instant::now();
                let nv12 = backend
                    .cpu_converter
                    .convert(frame.pixels())
                    .map_err(ScreenStreamError::CpuConvert)?;
                self.convert_elapsed += convert_start.elapsed();

                let submit_start = Instant::now();
                let accepted = self
                    .encoder
                    .try_submit_nv12(nv12, timestamp_100ns)
                    .map_err(ScreenStreamError::Submit)?;
                self.submit_elapsed += submit_start.elapsed();
                self.submit_count = self.submit_count.saturating_add(1);

                self.captured_frames = self.captured_frames.saturating_add(1);
                self.rebuild_backoff.record_success();
                // 新画面到达：清零复送窗口，等这张纹理编码成功后重新开窗。
                self.static_refresh.on_new_frame();
                self.pending_submit = Some(PendingSubmit::Real { accepted });
                if accepted {
                    self.submitted_frames = self.submitted_frames.saturating_add(1);
                    Ok(())
                } else {
                    // 软件编码器同步路径偶尔会拒收（上一段输出还没取走）；
                    // 这一帧直接丢弃，下一拍抓最新画面，符合实时桌面目标。
                    self.submit_rejected = self.submit_rejected.saturating_add(1);
                    debug!("GDI 路径编码器背压，丢弃当前帧");
                    Ok(())
                }
            }
        }
    }

    /// 桌面静止时按 rustdesk `static_refresh` 窗口复送上一张 NV12 纹理。
    ///
    /// 首次至少等 100 ms，之后按目标帧间隔推进，窗口用尽或熔断后停止；
    /// 还没抓到过任何帧时直接跳过：没有纹理可送，等下一次真实抓帧。
    fn submit_idle_frame(&mut self) -> Result<(), ScreenStreamError> {
        let Some(slot) = self.last_slot else {
            return Ok(());
        };
        if !self.static_refresh.should_repeat(Instant::now(), self.target_interval) {
            return Ok(());
        }
        let timestamp_100ns = self.elapsed_100ns();
        self.idle_reused = self.idle_reused.saturating_add(1);
        self.submit_slot(slot, timestamp_100ns, SubmitKind::Repeat)
    }

    /// 把指定槽位的 NV12 纹理提交给编码器，并更新提交/背压计数。
    ///
    /// `kind` 决定本拍结果在 `poll` 之后如何结算到静帧复送节拍器。
    fn submit_slot(
        &mut self,
        slot: usize,
        timestamp_100ns: i64,
        kind: SubmitKind,
    ) -> Result<(), ScreenStreamError> {
        let texture = self
            .converter
            .gpu_texture(slot)
            .ok_or(ScreenStreamError::MissingConvertedTexture { slot })?;
        let slice_index = self.converter.gpu_texture_slice(slot).unwrap_or(0);
        let submit_start = Instant::now();
        let accepted = self
            .encoder
            .try_submit(texture, slice_index, timestamp_100ns)
            .map_err(ScreenStreamError::Submit)?;
        self.submit_elapsed += submit_start.elapsed();
        self.submit_count = self.submit_count.saturating_add(1);
        self.pending_submit = Some(match kind {
            SubmitKind::Real => PendingSubmit::Real { accepted },
            SubmitKind::Repeat => PendingSubmit::Repeat { accepted },
        });
        if accepted {
            self.mark_slot_submitted(slot);
            self.submitted_frames = self.submitted_frames.saturating_add(1);
            Ok(())
        } else {
            // 编码器暂时不收：这一帧直接丢弃，下一拍抓最新画面，
            // 比把旧帧攒起来更符合实时桌面的目标。
            self.submit_rejected = self.submit_rejected.saturating_add(1);
            debug!("编码器背压，丢弃当前帧");
            Ok(())
        }
    }

    /// 记录某槽位最近一次被编码器接收时的累计提交帧序号。
    fn mark_slot_submitted(&mut self, slot: usize) {
        let slot_count = self.converter.slot_count();
        if self.slot_last_submit_serial.len() < slot_count {
            self.slot_last_submit_serial.resize(slot_count, 0);
        }
        if let Some(entry) = self.slot_last_submit_serial.get_mut(slot) {
            *entry = self.encoder.frames_submitted();
        }
    }

    /// 下一次 GPU 转换目标槽位是否已经可以安全覆盖。
    ///
    /// 该槽位上次被接收时的提交序号若尚未被编码器完成帧数追上，就说明编码器
    /// 可能还持有那一层纹理；未提交过或已完成则允许复用。
    fn can_reuse_next_slot(&self) -> bool {
        let next_slot = self.converter.next_slot_index();
        let Some(&last_serial) = self.slot_last_submit_serial.get(next_slot) else {
            return true;
        };
        last_serial == 0 || last_serial <= self.encoder.completed_frames()
    }

    /// 清空零拷贝槽位提交跟踪（编码器被替换后旧序号失效）。
    fn clear_slot_submission_tracking(&mut self) {
        self.slot_last_submit_serial.clear();
        self.zero_copy_slot_busy_since = None;
        self.last_pool_growth_at = if self.converter.slot_count() > INITIAL_OUTPUT_SLOT_COUNT {
            Some(Instant::now())
        } else {
            None
        };
    }

    /// 记录一次零拷贝自动降级，并按指数退避安排下一次恢复尝试。
    fn schedule_zero_copy_retry(&mut self) {
        self.force_cpu_input_hardware = true;
        self.zero_copy_retry_attempts = self.zero_copy_retry_attempts.saturating_add(1);
        let delay = zero_copy_retry_delay(self.zero_copy_retry_attempts);
        self.zero_copy_retry_at = Some(Instant::now() + delay);
        self.zero_copy_recovered_at = None;
        info!(
            attempts = self.zero_copy_retry_attempts,
            retry_in_secs = delay.as_secs(),
            "已安排零拷贝自动重试"
        );
    }

    /// 清零零拷贝自动重试状态（切到软件/非 DXGI 兜底，或确认无法恢复时）。
    fn clear_zero_copy_retry(&mut self) {
        self.zero_copy_retry_at = None;
        self.zero_copy_retry_attempts = 0;
        self.zero_copy_recovered_at = None;
    }

    /// 到点后自动尝试从 CPU 回读恢复为零拷贝硬件直通。
    fn maybe_retry_zero_copy(&mut self) -> Result<(), ScreenStreamError> {
        let Some(retry_at) = self.zero_copy_retry_at else {
            return Ok(());
        };
        if Instant::now() < retry_at {
            return Ok(());
        }
        if !self.force_cpu_input_hardware
            || !self.encoder.is_hardware()
            || !matches!(self.capture, CaptureBackend::Dxgi(_))
        {
            self.clear_zero_copy_retry();
            return Ok(());
        }
        info!(attempts = self.zero_copy_retry_attempts, "零拷贝自动重试：尝试恢复显存直通硬件编码");
        self.force_cpu_input_hardware = false;
        self.submitted_frames = 0;
        self.zero_copy_retry_at = None;
        match self.rebuild_pipeline_components(false) {
            Ok(()) => {
                if self.encoder.is_zero_copy_hardware() {
                    info!("零拷贝自动重试成功，已恢复显存直通");
                    self.zero_copy_recovered_at = Some(Instant::now());
                } else {
                    info!("零拷贝自动重试后仍为回读模式（可能被强制开关固定），停止自动重试");
                    self.clear_zero_copy_retry();
                }
                Ok(())
            }
            Err(error) => {
                self.force_cpu_input_hardware = true;
                if error.is_device_lost() {
                    self.zero_copy_retry_at = None;
                    warn!(%error, "零拷贝自动重试遇到 GPU 设备丢失，转为整链重建");
                    self.handle_device_lost()?;
                    if self.last_device_lost_rebuild_at.is_none() {
                        self.schedule_zero_copy_retry();
                    }
                } else {
                    self.schedule_zero_copy_retry();
                    warn!(%error, "零拷贝自动重试重建失败，稍后重试");
                }
                Ok(())
            }
        }
    }

    /// 零拷贝重试成功后连续稳定一段时间，清零重试退避计数。
    fn reset_zero_copy_retry_backoff_if_stable(&mut self) {
        let Some(recovered_at) = self.zero_copy_recovered_at else {
            return;
        };
        if !self.encoder.is_zero_copy_hardware() {
            self.zero_copy_recovered_at = None;
        } else if recovered_at.elapsed() >= ZERO_COPY_STABLE_RESET_INTERVAL {
            self.zero_copy_recovered_at = None;
            self.zero_copy_retry_attempts = 0;
        }
    }

    /// 零拷贝输出池扩容后若长期空闲，回收尾部不再被编码器引用的多余纹理。
    fn maybe_shrink_nv12_pool(&mut self) {
        let current = self.converter.slot_count();
        if current <= INITIAL_OUTPUT_SLOT_COUNT {
            self.last_pool_growth_at = None;
            return;
        }
        let Some(grown_at) = self.last_pool_growth_at else {
            return;
        };
        if grown_at.elapsed() < nv12_pool_idle_shrink_interval() {
            return;
        }
        let last_slot = self.last_slot.unwrap_or(0);
        let target = nv12_pool_shrink_target(current, INITIAL_OUTPUT_SLOT_COUNT, last_slot);
        if target >= current {
            self.last_pool_growth_at = Some(Instant::now());
            return;
        }
        let completed = self.encoder.completed_frames();
        let any_in_flight = (target..current).any(|slot| {
            self.slot_last_submit_serial
                .get(slot)
                .copied()
                .is_some_and(|serial| serial != 0 && serial > completed)
        });
        if any_in_flight {
            self.last_pool_growth_at = Some(Instant::now());
            return;
        }
        match self.converter.shrink_slots(target) {
            Ok(removed) if removed > 0 => {
                info!(
                    before = current,
                    after = self.converter.slot_count(),
                    removed,
                    "NV12 输出纹理池空闲回收"
                );
                self.last_pool_growth_at =
                    (self.converter.slot_count() > INITIAL_OUTPUT_SLOT_COUNT).then(Instant::now);
            }
            Ok(_) => {
                self.last_pool_growth_at = Some(Instant::now());
            }
            Err(error) => {
                debug!(%error, "NV12 输出纹理池空闲回收失败，稍后重试");
                self.last_pool_growth_at = Some(Instant::now());
            }
        }
    }
    /// GPU 设备丢失/暂停后的恢复流程。
    ///
    /// 与 [`Self::handle_access_lost`] 不同：`DEVICE_REMOVED/RESET/PAUSED`
    /// 后旧 `ID3D11Device` 不可复用，在原设备上重绑或重建转换器只会继续
    /// 报 `0x887A0005`。这里重建整条采集/转换/编码管线，并按 1 秒间隔重试
    /// 直到新设备创建成功；失败只记日志不向上抛，避免喂给 agent 停流计数。
    fn handle_device_lost(&mut self) -> Result<(), ScreenStreamError> {
        let now = Instant::now();
        if let Some(last) = self.last_device_lost_rebuild_at
            && now.saturating_duration_since(last) < DEVICE_LOST_REBUILD_INTERVAL
        {
            return Ok(());
        }
        self.last_device_lost_rebuild_at = Some(now);
        warn!(
            capture = self.capture.kind(),
            "检测到 GPU 设备丢失/暂停，重建整条屏幕采集与编码管道"
        );
        match self.rebuild_pipeline(false) {
            Ok(()) => {
                self.last_device_lost_rebuild_at = None;
                info!(
                    capture = self.capture.kind(),
                    width = self.converter.width(),
                    height = self.converter.height(),
                    hardware = self.encoder.is_hardware(),
                    encoder = self.encoder.encoder_name(),
                    "GPU 设备丢失恢复成功，屏幕流管道已重建"
                );
                Ok(())
            }
            Err(error) => {
                warn!(
                    error = %error,
                    retry_in_ms = DEVICE_LOST_REBUILD_INTERVAL.as_millis() as u64,
                    "GPU 设备丢失后整链重建失败，稍后重试"
                );
                Ok(())
            }
        }
    }

    /// 桌面复制会话失效后的恢复流程。
    ///
    /// 锁屏、UAC 安全桌面、改分辨率都会返回 `ACCESS_LOST`。这里做两件事：
    /// 1. 按指数退避（2/4/8/16/30 秒）限流，绝不允许主循环每拍重建；
    /// 2. 优先在原 D3D11 设备上重绑复制接口，只有几何尺寸变化才重建
    ///    转换器和编码器。
    ///
    /// 本函数不向上层返回错误：会话失效是预期状态，返回 `Err` 会让主循环
    /// 累计失败次数并最终停机，锁屏一晚上就再也起不来。
    fn handle_access_lost(&mut self) -> Result<(), ScreenStreamError> {
        let now = Instant::now();
        let wait = self.rebuild_backoff.remaining(now);
        if !wait.is_zero() {
            debug!(
                retry_in_ms = wait.as_millis() as u64,
                consecutive_failures = self.rebuild_backoff.consecutive_failures(),
                "桌面复制会话失效，仍在退避期"
            );
            return Ok(());
        }

        // 先记一次重试再真正重绑：重绑成功不代表会话恢复，下一次抓帧
        // 仍可能立刻失效，只有抓到帧才能清零退避。
        let retry_delay = self.rebuild_backoff.record_retry(now);
        let failures = self.rebuild_backoff.consecutive_failures();
        // GDI 后端没有「复制会话」，失效重绑只属于 DXGI。
        let rebind_result = match &mut self.capture {
            CaptureBackend::Dxgi(capture) => capture.rebind().map_err(ScreenStreamError::Capture),
            // WGC / GDI 没有 Desktop Duplication 会话，失效重绑只属于 DXGI。
            CaptureBackend::Wgc(_) | CaptureBackend::Gdi(_) => return Ok(()),
        };
        match rebind_result {
            Err(error) => {
                if error.is_device_lost() {
                    warn!(
                        error = %error,
                        "桌面复制重绑时检测到 GPU 设备丢失，改为重建整条图形管线"
                    );
                    return self.handle_device_lost();
                }
                warn!(
                    error = %error,
                    retry_in_ms = retry_delay.as_millis() as u64,
                    consecutive_failures = failures,
                    "桌面复制会话重绑失败，等待下一次重试"
                );
                // 连续失败说明 DXGI 在这个会话里可能已经永久不可用。
                // 实测：远程会话从 Disc 切回物理控制台后，DuplicateOutput
                // 持续返回 E_ACCESSDENIED（0x80070005），只重试 DXGI 会让
                // 画面永远停在最后一帧。达到阈值后改试 WGC/GDI。
                if failures >= DXGI_FALLBACK_AFTER_FAILURES {
                    let fallback_due = self
                        .last_dxgi_fallback_at
                        .map(|at| now.saturating_duration_since(at) >= DXGI_FALLBACK_RETRY_INTERVAL)
                        .unwrap_or(true);
                    if fallback_due {
                        self.last_dxgi_fallback_at = Some(now);
                        match self.rebuild_pipeline_avoiding_dxgi() {
                            Ok(()) => {
                                info!(
                                    consecutive_failures = failures,
                                    capture = self.capture.kind(),
                                    "DXGI 重绑连续失败，已降级到备用采集后端"
                                );
                            }
                            Err(fallback_error) => {
                                warn!(
                                    error = %fallback_error,
                                    retry_in_ms = retry_delay.as_millis() as u64,
                                    "备用采集后端也初始化失败，继续退避重试 DXGI"
                                );
                            }
                        }
                    }
                }
                Ok(())
            }
            Ok(false) => {
                // 设备、尺寸都没变：只把参考链和队列复位，编码器继续用。
                self.reset_after_session_resume();
                self.encoder.request_keyframe();
                info!(
                    consecutive_failures = failures,
                    width = self.converter.width(),
                    height = self.converter.height(),
                    "桌面复制会话已恢复（复用设备与编码器）"
                );
                Ok(())
            }
            Ok(true) => {
                // 分辨率或旋转变化：转换器和编码器依赖尺寸，必须重建；
                // 仍优先复用现有 D3D11 设备，失败才退回整条管道重建。
                match self.rebuild_pipeline_components(false) {
                    Ok(()) => {
                        info!(
                            width = self.converter.width(),
                            height = self.converter.height(),
                            consecutive_failures = failures,
                            "桌面复制几何变化，转换器与编码器已重建"
                        );
                    }
                    Err(error) => {
                        warn!(
                            error = %error,
                            consecutive_failures = failures,
                            "几何变化后重建转换器/编码器失败，尝试整条管道重建"
                        );
                        if error.is_device_lost() {
                            return self.handle_device_lost();
                        }
                        if let Err(rebuild_error) = self.rebuild_pipeline(true) {
                            warn!(
                                error = %rebuild_error,
                                retry_in_ms = retry_delay.as_millis() as u64,
                                "整条屏幕流管道重建失败，等待下一次重试"
                            );
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// 屏幕推流从「管线保温」暂停态恢复：重建转换器/编码器并清掉旧队列与参考链。
    ///
    /// 保温期间硬件编码器空闲后首选依赖 ForceKeyFrame 补 IDR 在本机 AMD
    /// 驱动上偶发延迟近 1 秒（前端会连续冻结请求 IDR）；直接重建转换器与
    /// 编码器可复用已建好的 DXGI 采集设备，同时保证恢复后第一帧就是 IDR。
    /// 同时重置自适应评估基准，避免把整段空闲时间算成「画面活跃但零出帧」。
    pub fn reset_after_idle(&mut self) -> Result<(), ScreenStreamError> {
        let force_software = !self.encoder.is_hardware();
        let rebuild_result = self.rebuild_pipeline_components(force_software);
        if rebuild_result.is_err() {
            // 重建失败也至少复位本地队列/参考链并请求关键帧，继续尝试出图。
            self.reset_after_session_resume();
            self.encoder.request_keyframe();
        }
        let now = Instant::now();
        self.last_bitrate_eval = now;
        self.last_resolution_eval = now;
        self.last_bitrate_send_failures = self.transport_send_failures;
        self.last_bitrate_dropped_frames = 0;
        self.last_bitrate_skips = self.backpressure_skips;
        self.last_adaptation_emitted_packets = self.emitted_packets;
        self.last_adaptation_captured_frames = self.captured_frames;
        self.last_adaptation_no_change_calls = self.no_change_calls;
        self.throughput_limited_windows = 0;
        rebuild_result
    }

    /// 会话恢复后清掉旧参考链的状态；保留帧序号与累计统计。
    fn reset_after_session_resume(&mut self) {
        // 失效前编码好的帧继续补发没有意义，清空后由关键帧重建参考链。
        self.queue = ScreenFrameQueue::new();
        self.throttle.take();
        self.last_slot = None;
        self.encoder.clear_pending_readback();
        reset_static_refresh_for_encoder(&mut self.static_refresh, self.encoder.is_amf());
        self.pending_submit = None;
        self.throughput_limited_windows = 0;
        self.last_output_at = Instant::now();
        // 重建后编码器会重新请求 IDR，背压状态一并复位；否则旧起点会让
        // 恢复后的第一拍立刻触发「持续背压」补帧逻辑。
        self.backpressure_since_us = None;
        self.keyframe_requested = true;
        self.keyframe_requested_at_us = Some(self.started.elapsed().as_micros() as u64);
    }

    /// 按新码率调整编码器：优先运行中热更新，驱动不支持时再重建。
    ///
    /// 本机 AMDh264Encoder 实测支持在线改写 MeanBitRate/MaxBitRate，热更新
    /// 可避免重建编码器带来的预热、丢帧和参考链重置；只有热更新被驱动拒绝
    /// 或当前为软件编码器时才回退到换新编码器实例。
    fn rebuild_encoder_at_bitrate(&mut self, bitrate_bps: u32) -> Result<(), ScreenStreamError> {
        if self.encoder.update_bitrate(bitrate_bps) {
            self.current_bitrate_bps = bitrate_bps;
            // 仍然记录最近变更时刻，沿用升档冷却策略避免来回震荡。
            self.last_adaptive_rebuild_at = Instant::now();
            info!(bitrate_bps, encoder = self.encoder.encoder_name(), "屏幕流编码器已热更新码率");
            return Ok(());
        }
        let width = self.converter.width();
        let height = self.converter.height();
        let config = MfEncoderConfig::new(width, height, self.target_fps, bitrate_bps);
        // 硬件编码只在 DXGI 链路上成立；WGC/GDI 或已降级为软件编码时
        // 继续用软件编码，避免重建把刚踩过的硬件兼容问题带回来。
        let use_hardware =
            self.encoder.is_hardware() && matches!(self.capture, CaptureBackend::Dxgi(_));
        let mut encoder = if use_hardware {
            ScreenEncoder::new_with_options(
                self.capture.device(),
                self.capture.context(),
                config,
                !self.force_cpu_input_hardware,
            )?
        } else {
            ScreenEncoder::new_software(self.capture.device(), self.capture.context(), config)?
        };
        encoder.request_keyframe();

        self.encoder = encoder;
        self.clear_slot_submission_tracking();
        self.current_bitrate_bps = bitrate_bps;
        // 记录升档重建时刻，冷却期内不再触发下一次自适应重建。
        self.last_adaptive_rebuild_at = Instant::now();
        // 换编码器后旧参考链失效：清空待发队列并立即补 IDR。
        self.reset_after_session_resume();
        // 队列已被重建，累计丢帧数归零；基准同步归零，否则下一个窗口
        // 的差值会被旧的较大基准吃掉，丢帧压力量不出来。
        self.last_bitrate_dropped_frames = 0;
        info!(
            bitrate_bps,
            width,
            height,
            hardware = self.encoder.is_hardware(),
            "屏幕流编码器已按新码率重建"
        );
        Ok(())
    }

    /// 每个评估窗口同时决策「分辨率」与「码率」。
    ///
    /// 只在 UDP 通道提供发送失败测点时启用；窗口指标来自累计计数的差值，
    /// 所以重建后不需要清零累计值，只需要把评估基准前移。
    /// 顺序固定：先降分辨率（像素量一次降 20%~40%，比调码率更直接），
    /// 再在**新分辨率下**决定码率。分辨率重建成功后本窗口不再评估码率——
    /// 新编码器的码控还没跑过任何数据，立刻再调只会白重建一次。
    fn evaluate_adaptation_if_due(&mut self) {
        if !self.transport_signal_available {
            return;
        }
        // 码率与分辨率共用同一个 2 秒节拍，不额外起定时器；
        // 两个时刻都读一次，避免其中一个成为「只写不读」的死字段。
        let bitrate_due = self.last_bitrate_eval.elapsed() >= BITRATE_EVAL_INTERVAL;
        let resolution_due = self.last_resolution_eval.elapsed() >= BITRATE_EVAL_INTERVAL;
        if !bitrate_due && !resolution_due {
            return;
        }

        let stats = self.queue.stats();
        let window = BitrateWindow {
            send_failures: self
                .transport_send_failures
                .saturating_sub(self.last_bitrate_send_failures),
            dropped_frames: stats.dropped_frames.saturating_sub(self.last_bitrate_dropped_frames),
            backpressure_skips: self.backpressure_skips.saturating_sub(self.last_bitrate_skips),
        };
        // 吞吐判据要用窗口内的真实出帧量，必须在基准前移之前算。
        let emitted_delta =
            self.emitted_packets.saturating_sub(self.last_adaptation_emitted_packets);
        let captured_delta =
            self.captured_frames.saturating_sub(self.last_adaptation_captured_frames);
        let no_change_delta =
            self.no_change_calls.saturating_sub(self.last_adaptation_no_change_calls);
        self.last_adaptation_emitted_packets = self.emitted_packets;
        self.last_adaptation_captured_frames = self.captured_frames;
        self.last_adaptation_no_change_calls = self.no_change_calls;
        // 窗口的真实长度：重建失败冷却会把上一次评估时刻推到未来，
        // 此时 `elapsed()` 饱和为 0，用评估周期兜底避免零长度窗口。
        let window_elapsed = self.last_bitrate_eval.elapsed().max(BITRATE_EVAL_INTERVAL);
        // 先把基准前移，再决定是否重建：重建失败时下一个窗口照常评估，
        // 不会因为基准没动而把同一段压力重复计算。
        self.last_bitrate_send_failures = self.transport_send_failures;
        self.last_bitrate_dropped_frames = stats.dropped_frames;
        self.last_bitrate_skips = self.backpressure_skips;
        let now = Instant::now();
        self.last_bitrate_eval = now;
        self.last_resolution_eval = now;

        // 窗口必须同时满足「链路无压力」和「编码器吞吐达标」才算干净。
        // 帧率低的时候链路当然不会报错，只看传输信号会把「编码器跑不动」
        // 误判成「带宽有余量」，进而升档 → 重建 → 帧率更低（自激环）。
        let throughput_ok = throughput_is_healthy(emitted_delta, window_elapsed, self.target_fps);
        let throughput_limited = throughput_is_limited(
            emitted_delta,
            captured_delta,
            no_change_delta,
            window_elapsed,
            self.target_fps,
        );
        if throughput_limited {
            self.throughput_limited_windows = self.throughput_limited_windows.saturating_add(1);
            debug!(
                emitted = emitted_delta,
                captured = captured_delta,
                no_change = no_change_delta,
                window_secs = window_elapsed.as_secs_f64(),
                target_fps = self.target_fps,
                windows = self.throughput_limited_windows,
                "画面活跃但编码吞吐低于目标，累计降档窗口"
            );
        } else {
            self.throughput_limited_windows = 0;
        }
        if !throughput_ok {
            debug!(
                emitted = emitted_delta,
                window_secs = window_elapsed.as_secs_f64(),
                target_fps = self.target_fps,
                "编码器吞吐未达标，本窗口不计入干净窗口"
            );
        }
        if window.is_pressured() || !window.is_clean() || !throughput_ok {
            self.bitrate_clean_windows = 0;
            self.resolution_clean_windows = 0;
        } else {
            self.bitrate_clean_windows = self.bitrate_clean_windows.saturating_add(1);
            // 吞吐不足时不让分辨率「干净窗口」累积，避免刚降档又按干净窗口升回去。
            if throughput_limited {
                self.resolution_clean_windows = 0;
            } else {
                self.resolution_clean_windows = self.resolution_clean_windows.saturating_add(1);
            }
        }

        // 分辨率优先：只有码率已经压到下限仍压不住，才值得牺牲清晰度。
        let at_min_bitrate = self.current_bitrate_bps <= SCREEN_MIN_BITRATE_BPS;
        // 只有 DXGI 链路具备 GPU 缩放；其它采集路径的重建函数会原样返回，
        // 不提前拦住就会每个窗口都算出一个永远不会执行的升/降档决策。
        let can_scale = matches!(self.capture, CaptureBackend::Dxgi(_));
        // 升档冷却与降档无关：降档是救火，任何时候都放行。
        let raise_ready = adaptive_raise_ready(self.last_adaptive_rebuild_at, now);
        let planned_rank = self.current_resolution_tier.quality_rank();
        let planned_tier = if can_scale {
            Self::plan_resolution_change_with_throughput(
                self.current_resolution_tier,
                window,
                self.resolution_clean_windows,
                at_min_bitrate,
                self.throughput_limited_windows,
            )
            // 升分辨率会把像素量一次抬 20%~44%，必须等编码器预热结束。
            .filter(|tier| tier.quality_rank() <= planned_rank || raise_ready)
            .filter(|tier| {
                tier.quality_rank() <= planned_rank
                    || resolution_raise_allowed(*tier, self.throughput_resolution_cap)
            })
        } else {
            None
        };
        if let Some(tier) = planned_tier {
            let throughput_downgrade = tier.quality_rank() < planned_rank
                && self.throughput_limited_windows >= RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS;
            match self.rebuild_converter_at_resolution(tier) {
                Ok(()) => {
                    if throughput_downgrade {
                        // 记下产能上限：后续可以升回不高于该档位，但不反复升回
                        // 已经证明跑不满目标帧率的更高档位。
                        self.throughput_resolution_cap =
                            Some(match self.throughput_resolution_cap {
                                Some(cap) if cap.quality_rank() < tier.quality_rank() => cap,
                                _ => tier,
                            });
                    }
                    // 新分辨率下链路稳不稳要重新观察：降档后立刻反弹、
                    // 升档后才发现撑不住，都靠这两个计数重新累积。
                    self.bitrate_clean_windows = 0;
                    self.resolution_clean_windows = 0;
                    self.last_bitrate_eval = now;
                    self.last_resolution_eval = now;
                    return;
                }
                Err(error) => {
                    // 与码率重建同样的冷却手段：把评估时刻推到未来，
                    // `elapsed()` 对未来时刻饱和为 0，冷却期内直接提前返回。
                    let retry_at = now + RESOLUTION_REBUILD_FAILURE_COOLDOWN;
                    self.last_bitrate_eval = retry_at;
                    self.last_resolution_eval = retry_at;
                    warn!(
                        error = %error,
                        tier = tier.name(),
                        cooldown_secs = RESOLUTION_REBUILD_FAILURE_COOLDOWN.as_secs(),
                        "自适应分辨率重建失败，保持当前档位并进入冷却"
                    );
                    return;
                }
            }
        }

        let Some(next_bps) =
            Self::plan_bitrate_change(self.current_bitrate_bps, window, self.bitrate_clean_windows)
        else {
            return;
        };
        // 升码率受冷却节拍限制，避免每个评估窗口连续上探造成画质/带宽震荡；
        // 降码率不受限制。硬件编码器支持热更新时不会再重建编码器。
        if next_bps > self.current_bitrate_bps && !raise_ready {
            debug!(
                current_bps = self.current_bitrate_bps,
                target_bps = next_bps,
                cooldown_secs = ENCODER_REBUILD_MIN_INTERVAL.as_secs(),
                "自适应升码率处于冷却期，本窗口保持不动"
            );
            return;
        }

        match self.rebuild_encoder_at_bitrate(next_bps) {
            Ok(()) => {
                // 变更后重新累计干净窗口：升码率要重新攒两个窗口，
                // 降码率后也要先观察到链路确实稳住，避免立刻反弹。
                self.bitrate_clean_windows = 0;
            }
            Err(error) => {
                // 冷却：把评估时刻推到未来，`elapsed()` 对未来时刻饱和为 0，
                // 于是这 10 秒内的每一拍都会提前返回，不会重复重试。
                self.last_bitrate_eval = Instant::now() + BITRATE_REBUILD_FAILURE_COOLDOWN;
                warn!(
                    error = %error,
                    target_bitrate_bps = next_bps,
                    cooldown_secs = BITRATE_REBUILD_FAILURE_COOLDOWN.as_secs(),
                    "自适应码率重建编码器失败，保持当前码率并进入冷却"
                );
            }
        }
    }

    /// 纯函数形式的分辨率决策：便于脱离 DXGI/MF 做单元测试。
    ///
    /// 降档条件：本窗口有压力且码率已在下限——先牺牲码率保流畅，
    /// 码率救不回来才牺牲清晰度。升档条件：连续
    /// `RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE` 个干净窗口，且码率还有
    /// 余量（不在下限），否则升回来会立刻因为带宽不足再降下去。
    #[cfg(test)]
    fn plan_resolution_change(
        current: ResolutionTier,
        window: BitrateWindow,
        clean_windows: u8,
        at_min_bitrate: bool,
    ) -> Option<ResolutionTier> {
        Self::plan_resolution_change_with_throughput(
            current,
            window,
            clean_windows,
            at_min_bitrate,
            0,
        )
    }

    /// 带吞吐降档窗口数的分辨率决策。
    ///
    /// 优先级：链路压力且码率已到下限 → 画面活跃但连续多个窗口编码吞吐
    /// 低于目标 90% → 连续干净窗口且码率有余量时升档。
    fn plan_resolution_change_with_throughput(
        current: ResolutionTier,
        window: BitrateWindow,
        clean_windows: u8,
        at_min_bitrate: bool,
        throughput_limited_windows: u8,
    ) -> Option<ResolutionTier> {
        if window.is_pressured() && at_min_bitrate {
            return current.next_lower();
        }
        if throughput_limited_windows >= RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS {
            return current.next_lower();
        }
        if window.is_clean()
            && clean_windows >= RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE
            && !at_min_bitrate
        {
            return current.next_higher();
        }
        None
    }

    /// 按目标档位重建转换器与编码器（只对 DXGI 生效）。
    ///
    /// 采集器与桌面纹理不动，缩放由 NV12 转换器里的视频处理器在 GPU 内
    /// 重采样完成，因此不需要重绑 `IDXGIOutputDuplication`。WGC/GDI 是
    /// CPU 路径，这类虚拟机上链路瓶颈通常不是带宽，缩分辨率只会多占
    /// 一次 CPU 重采样，保持原尺寸即可。
    fn rebuild_converter_at_resolution(
        &mut self,
        tier: ResolutionTier,
    ) -> Result<(), ScreenStreamError> {
        if !matches!(self.capture, CaptureBackend::Dxgi(_)) {
            debug!("CPU 采集路径不支持自适应分辨率，保持原尺寸");
            return Ok(());
        }

        let capture_width = self.capture.width();
        let capture_height = self.capture.height();
        // 90°/270° 时转换器输出宽高与桌面纹理互换，缩放基准必须先换成
        // 旋转后的尺寸，否则画面比例会被二次拉伸。
        let (base_width, base_height) = if rotation_swaps_dimensions(self.capture.rotation()) {
            (capture_height, capture_width)
        } else {
            (capture_width, capture_height)
        };
        let (capped_width, capped_height) =
            apply_max_height_cap(base_width, base_height, self.max_output_height);
        let (width, height) = scale_dimensions(capped_width, capped_height, tier);

        let converter = Nv12Converter::new_scaled(
            self.capture.device(),
            self.capture.context(),
            capture_width,
            capture_height,
            self.capture.rotation(),
            width,
            height,
        )?;
        // 已经在软件编码的链路上继续保持软件编码，别把踩过的硬件兼容
        // 问题带回来；硬件链路上缩小分辨率不影响硬件编码可用性。
        let use_hardware = self.encoder.is_hardware();
        let next_bitrate = recommended_bitrate_bps(width, height, self.target_fps);
        let config = MfEncoderConfig::new(width, height, self.target_fps, next_bitrate);
        let mut encoder = if use_hardware {
            ScreenEncoder::new_with_options(
                self.capture.device(),
                self.capture.context(),
                config,
                !self.force_cpu_input_hardware,
            )?
        } else {
            ScreenEncoder::new_software(self.capture.device(), self.capture.context(), config)?
        };
        encoder.request_keyframe();

        self.converter = FrameConverter::Gpu(converter);
        self.encoder = encoder;
        self.clear_slot_submission_tracking();
        self.current_bitrate_bps = next_bitrate;
        self.current_resolution_tier = tier;
        self.throughput_limited_windows = 0;
        self.last_adaptation_emitted_packets = self.emitted_packets;
        self.last_adaptation_captured_frames = self.captured_frames;
        self.last_adaptation_no_change_calls = self.no_change_calls;
        // 记录升档重建时刻，冷却期内不再触发下一次自适应重建。
        self.last_adaptive_rebuild_at = Instant::now();
        // 尺寸变了，旧参考链与待发队列全部作废，由 IDR 重建。
        self.reset_after_session_resume();
        // 队列已重建，累计丢帧基准同步归零，否则下一窗口量不出压力。
        self.last_bitrate_dropped_frames = 0;
        info!(
            tier = tier.name(),
            width,
            height,
            hardware = self.encoder.is_hardware(),
            "屏幕流已按新分辨率重建转换器/编码器"
        );
        Ok(())
    }

    /// 纯函数形式的码率决策：便于脱离 DXGI/MF 做单元测试。
    ///
    /// 有压力时按 `BITRATE_LOWER_FACTOR` 快降；连续
    /// `BITRATE_CLEAN_WINDOWS_BEFORE_RAISE` 个干净窗口才按
    /// `BITRATE_RAISE_FACTOR` 慢升；其余情况保持不动。
    fn plan_bitrate_change(
        current_bps: u32,
        window: BitrateWindow,
        clean_windows: u8,
    ) -> Option<u32> {
        if window.is_pressured() {
            if current_bps <= SCREEN_MIN_BITRATE_BPS {
                return None;
            }
            let lowered = (f64::from(current_bps) * BITRATE_LOWER_FACTOR) as u32;
            let next = lowered.clamp(SCREEN_MIN_BITRATE_BPS, SCREEN_MAX_BITRATE_BPS);
            return (next < current_bps).then_some(next);
        }

        if !window.is_clean() || clean_windows < BITRATE_CLEAN_WINDOWS_BEFORE_RAISE {
            return None;
        }
        if current_bps >= SCREEN_MAX_BITRATE_BPS {
            return None;
        }
        let raised = (f64::from(current_bps) * BITRATE_RAISE_FACTOR) as u32;
        let next = raised.clamp(SCREEN_MIN_BITRATE_BPS, SCREEN_MAX_BITRATE_BPS);
        (next > current_bps).then_some(next)
    }

    /// 只用当前 D3D11 设备重建转换器与编码器。
    ///
    /// 采集器由调用方保证已经绑定到当前桌面尺寸；本函数不碰
    /// `IDXGIOutputDuplication`，因此不会额外创建 GPU 设备。
    fn rebuild_pipeline_components(
        &mut self,
        force_software: bool,
    ) -> Result<(), ScreenStreamError> {
        let (converter, mut encoder) = build_components(
            &self.capture,
            force_software,
            !self.force_cpu_input_hardware,
            self.target_fps,
            self.max_output_height,
        )?;
        encoder.request_keyframe();

        self.converter = converter;
        self.encoder = encoder;
        self.clear_slot_submission_tracking();
        self.reset_after_session_resume();

        info!(
            width = self.converter.width(),
            height = self.converter.height(),
            converter = self.converter.kind(),
            hardware = self.encoder.is_hardware(),
            "屏幕流管道已重建"
        );
        Ok(())
    }

    /// 重建采集/转换/编码链路，保留帧序号与队列。
    ///
    /// 分辨率或旋转变化后转换器必须重建，所以这里整条链路一起换。
    /// 正常恢复路径应优先走 [`Self::handle_access_lost`] 的原地重绑，
    /// 本函数只用于硬件看门狗和重绑失败后的兜底。
    fn rebuild_pipeline(&mut self, force_software: bool) -> Result<(), ScreenStreamError> {
        // 先全部建好再替换：中途失败时旧管道仍然完整，不会留下
        // 「采集器新、转换器旧」的半成品状态。重建同样走「DXGI 优先、
        // GDI 兜底」，避免现场偶发的设备创建失败把整条流打死。
        let capture = create_capture_backend(usize::from(self.monitor_index))?;
        let actual_monitor_index = capture.monitor_index();
        let (converter, mut encoder) = build_components(
            &capture,
            force_software,
            !self.force_cpu_input_hardware,
            self.target_fps,
            self.max_output_height,
        )?;
        encoder.request_keyframe();

        self.monitor_index = actual_monitor_index;
        crate::dispatch::input::set_active_monitor_rect(capture.desktop_rect());
        self.capture = capture;
        self.converter = converter;
        self.encoder = encoder;
        self.clear_slot_submission_tracking();
        // 旧队列里的帧属于旧尺寸/旧参考链，继续发会让接收端花屏。
        self.reset_after_session_resume();

        info!(
            width = self.converter.width(),
            height = self.converter.height(),
            converter = self.converter.kind(),
            hardware = self.encoder.is_hardware(),
            "屏幕流管道已重建"
        );
        Ok(())
    }

    /// 跳过 DXGI，直接用 WGC（失败再 GDI）重建整条管道。
    ///
    /// 不能复用 [`Self::rebuild_pipeline`]：它总是先试 DXGI，在
    /// `E_ACCESSDENIED` 持续存在时永远轮不到 WGC。本方法只用于
    /// 「DXGI 已确认不可用」的降级路径。
    fn rebuild_pipeline_avoiding_dxgi(&mut self) -> Result<(), ScreenStreamError> {
        let capture = match create_wgc_backend() {
            Ok(backend) => CaptureBackend::Wgc(backend),
            Err(wgc_error) => {
                warn!(error = %wgc_error, "WGC 降级失败，改用 GDI BitBlt 最后兜底");
                create_gdi_backend()?
            }
        };
        let (converter, mut encoder) =
            build_components(&capture, false, false, self.target_fps, self.max_output_height)?;
        encoder.request_keyframe();

        self.capture = capture;
        self.converter = converter;
        self.encoder = encoder;
        self.clear_slot_submission_tracking();
        // 旧队列属于旧尺寸/旧参考链，继续发会让接收端花屏。
        self.reset_after_session_resume();
        self.clear_zero_copy_retry();

        info!(
            width = self.converter.width(),
            height = self.converter.height(),
            capture = self.capture.kind(),
            converter = self.converter.kind(),
            hardware = self.encoder.is_hardware(),
            "屏幕流管道已降级重建（跳过 DXGI）"
        );
        Ok(())
    }

    /// WGC 采集分辨率变化后重建 CPU 转换器与软件编码器。
    ///
    /// 编码器尺寸在配置阶段固定，分辨率一变就必须重建；这里只替换
    /// 后端里的转换器、复用缓冲区和传入的编码器，不动 WGC 采集器本身。
    fn rebuild_wgc_components(
        backend: &mut WgcBackend,
        encoder: &mut ScreenEncoder,
        width: u32,
        height: u32,
        target_fps: u32,
    ) -> Result<(), ScreenStreamError> {
        let converter = Nv12CpuConverter::new(width, height)?;
        backend.last_nv12.resize(nv12_buffer_len(width, height), 0);
        let config = MfEncoderConfig::new(width, height, target_fps, DEFAULT_BITRATE_BPS);
        let mut new_encoder =
            ScreenEncoder::new_software(backend.device(), backend.context(), config)?;
        new_encoder.request_keyframe();
        backend.cpu_converter = converter;
        *encoder = new_encoder;
        Ok(())
    }

    /// GDI 采集分辨率变化后重建 CPU 转换器与软件编码器。
    ///
    /// 编码器尺寸在配置阶段固定，分辨率一变就必须重建；这里只替换
    /// `backend` 里的转换器和传入的编码器，不动采集器与 WARP 设备。
    fn rebuild_gdi_components(
        backend: &mut GdiBackend,
        encoder: &mut ScreenEncoder,
        width: u32,
        height: u32,
        target_fps: u32,
    ) -> Result<(), ScreenStreamError> {
        let converter = Nv12CpuConverter::new(width, height)?;
        let config = MfEncoderConfig::new(width, height, target_fps, DEFAULT_BITRATE_BPS);
        let mut new_encoder =
            ScreenEncoder::new_software(backend.device(), backend.context(), config)?;
        new_encoder.request_keyframe();
        backend.cpu_converter = converter;
        *encoder = new_encoder;
        Ok(())
    }
    /// 相对推流起点的微秒数，单位 100 纳秒，供 MF 编码器做时间戳。
    fn elapsed_100ns(&self) -> i64 {
        // 100 纳秒 = 100 毫微秒；用 try_from 防止极端长跑后溢出成负数。
        i64::try_from(self.started.elapsed().as_nanos() / 100).unwrap_or(i64::MAX)
    }

    /// 每 5 秒打一条汇总，便于拿日志算 fps 和丢帧趋势。
    fn log_stats_if_due(&mut self) {
        if self.last_stats.elapsed() < STATS_LOG_INTERVAL {
            return;
        }
        let stats = self.queue.stats();
        let window = self.last_stats.elapsed().as_secs_f64().max(f64::EPSILON);
        // 窗口内新增的码流段数：累计值直接除窗口会得到随运行时长单调上升的假帧率。
        let window_packets = self.emitted_packets.saturating_sub(self.last_emitted_packets);
        // 空样本：编码器跳过重复画面时只给事件不给数据（AMD VCE 实测）；
        // 垃圾样本：给了字节但没有 Annex-B 起始码，已在编码器层丢弃。
        // 两者都代表「这批输入已经处理完」，不属于在途量，必须从积压里扣掉；
        // 否则静态桌面下这个数会线性上涨，看起来像内存泄漏。
        let skipped = self.encoder.empty_outputs();
        let garbage = self.encoder.garbage_outputs();
        // 窗口内真实推进了多少拍、发出多少帧；累计值只能看趋势，不能看速率。
        let window_pumps = self.pump_calls.saturating_sub(self.last_pump_calls);
        let window_sends = self.send_frames.saturating_sub(self.last_send_frames);
        // 以下各阶段耗时同样只统计本窗口。旧实现直接拿累计耗时除以累计次数，
        // 得到的是「从推流开始到现在的总平均」，被早期静止段稀释后会严重低估
        // 动态画面的真实单帧成本，优化时会看错方向。
        let window_captured = self.captured_frames.saturating_sub(self.last_captured_frames);
        let window_ticks = self.tick_count.saturating_sub(self.last_tick_count);
        let window_sleeps = self.sleep_calls.saturating_sub(self.last_sleep_calls);
        let window_submit_count = self.submit_count.saturating_sub(self.last_submit_count);
        let window_copy_back_frames =
            self.encoder.copy_back_frames().saturating_sub(self.last_copy_back_frames);
        // 真正的在途量：已提交 - 已出码流 - 空样本 - 垃圾样本。
        let in_flight = self
            .submitted_frames
            .saturating_sub(self.emitted_packets)
            .saturating_sub(skipped)
            .saturating_sub(garbage);
        info!(
            capture = self.capture.kind(),
            converter = self.converter.kind(),
            hardware = self.encoder.is_hardware(),
            encoder = self.encoder.encoder_name(),
            // 当前自适应码率与分辨率：掉帧/延迟异常时先看两者是否已降到最低。
            bitrate_bps = self.current_bitrate_bps,
            resolution = self.current_resolution_tier.name(),
            submitted = self.submitted_frames,
            encoded = self.emitted_packets,
            delivered = stats.delivered_frames,
            queued = stats.len,
            dropped = stats.dropped_frames,
            dropped_keyframes = stats.dropped_keyframes,
            pump_calls = self.pump_calls,
            input_ready_calls = self.input_ready_calls,
            captured_frames = self.captured_frames,
            no_change_calls = self.no_change_calls,
            submit_rejected = self.submit_rejected,
            idle_reused = self.idle_reused,
            // 当前复送窗口已产出码流的帧数与上限；两者相等说明本轮补送已用完。
            repeat_outputs = self.static_refresh.repeat_outputs(),
            repeat_limit = self.static_refresh.repeat_limit(),
            in_flight = in_flight,
            skipped_frames = skipped,
            garbage_frames = garbage,
            // 传输层发送失败累计与背压跳过拍数：判断「编码侧没问题但链路发不出去」。
            transport_send_failures = self.transport_send_failures,
            backpressure_skips = self.backpressure_skips,
            encode_fps = window_packets as f64 / window,
            pump_fps = window_pumps as f64 / window,
            send_fps = window_sends as f64 / window,
            // 各阶段单帧平均耗时（毫秒）。帧率上不去时先看这四个数：
            // 哪一段最大，优化就落在哪一段，不要靠猜。
            capture_ms = average_ms(
                self.capture_elapsed.saturating_sub(self.last_capture_elapsed),
                window_captured
            ),
            convert_ms = average_ms(
                self.convert_elapsed.saturating_sub(self.last_convert_elapsed),
                window_captured
            ),
            submit_ms = average_ms(
                self.submit_elapsed.saturating_sub(self.last_submit_elapsed),
                window_submit_count
            ),
            // GPU→CPU 回读成本：软件路径一直存在；硬件路径为了绕开 AMD 驱动的无效样本也会回读。
            copy_back_ms = average_ms(
                self.encoder.copy_back_elapsed().saturating_sub(self.last_copy_back_elapsed),
                window_copy_back_frames
            ),
            poll_ms =
                average_ms(self.poll_elapsed.saturating_sub(self.last_poll_elapsed), window_pumps),
            pump_ms =
                average_ms(self.pump_elapsed.saturating_sub(self.last_pump_elapsed), window_pumps),
            send_ms =
                average_ms(self.send_elapsed.saturating_sub(self.last_send_elapsed), window_sends),
            // 相邻 pump 起始时刻的真实间隔与请求睡眠时长。若 tick_ms 远大于
            // 各阶段耗时之和，说明时间丢在定时器/调度，而不是编码器本身。
            tick_ms =
                average_ms(self.tick_elapsed.saturating_sub(self.last_tick_elapsed), window_ticks),
            sleep_ms = average_ms(
                self.sleep_elapsed.saturating_sub(self.last_sleep_elapsed),
                window_sleeps
            ),
            "屏幕流编码统计"
        );
        self.last_emitted_packets = self.emitted_packets;
        self.last_pump_calls = self.pump_calls;
        self.last_send_frames = self.send_frames;
        // 打点后整体前移窗口基准；漏掉任何一个都会让该指标退回累计口径。
        self.last_capture_elapsed = self.capture_elapsed;
        self.last_convert_elapsed = self.convert_elapsed;
        self.last_submit_elapsed = self.submit_elapsed;
        self.last_submit_count = self.submit_count;
        self.last_poll_elapsed = self.poll_elapsed;
        self.last_pump_elapsed = self.pump_elapsed;
        self.last_send_elapsed = self.send_elapsed;
        self.last_tick_elapsed = self.tick_elapsed;
        self.last_tick_count = self.tick_count;
        self.last_sleep_elapsed = self.sleep_elapsed;
        self.last_sleep_calls = self.sleep_calls;
        self.last_copy_back_elapsed = self.encoder.copy_back_elapsed();
        self.last_copy_back_frames = self.encoder.copy_back_frames();
        self.last_captured_frames = self.captured_frames;
        self.last_stats = Instant::now();
    }

    /// 记录一次 `pump()` 的总耗时。
    ///
    /// 这个值覆盖采集、转换、提交和取码流的全部开销，用于判断「一拍」到底
    /// 花多久；单看某一段的耗时容易漏掉调度与锁竞争。
    pub fn record_pump_elapsed(&mut self, elapsed: Duration) {
        self.pump_elapsed += elapsed;
    }

    /// 记录一次拍内实际睡眠时长。
    pub fn record_sleep_elapsed(&mut self, elapsed: Duration) {
        self.sleep_elapsed += elapsed;
        self.sleep_calls = self.sleep_calls.saturating_add(1);
    }

    /// 接收传输层发送失败累计数，换算成上一拍增量供编码前背压判断。
    ///
    /// 由 `screen_bridge` 在每拍 `pump()` 前调用一次。计数值回退（通道重建、
    /// 计数器归零）时用饱和减法得到 0 增量，不会误判成巨大背压。
    pub fn note_transport_pressure(&mut self, send_failures: Option<u64>) {
        match send_failures {
            Some(total) => {
                self.transport_send_failure_delta =
                    total.saturating_sub(self.transport_send_failures);
                self.transport_send_failures = total;
                self.transport_signal_available = true;
            }
            None => {
                // 没有 UDP 通道时不存在发送失败测点：增量归零，并关闭
                // 自适应码率，避免把「无信号」误当成「链路完全健康」。
                self.transport_send_failure_delta = 0;
                self.transport_signal_available = false;
            }
        }
    }

    /// 判断当前是否应该在编码前跳过一次抓帧/提交。
    ///
    /// 判据是「上一拍发送失败数据报增量」而不是发件箱水位：UDP 分支每帧
    /// 入队后立刻冲刷，发件箱永远是空的，水位信号无效（2026-11 实测）。
    /// 关键帧在途时必须放行，否则接收端永远等不到恢复参考链的 IDR。
    fn should_skip_submit(send_failure_delta: u64, keyframe_requested: bool) -> bool {
        !keyframe_requested && send_failure_delta >= SEND_FAILURE_BACKPRESSURE_DATAGRAMS
    }

    /// 记录一次屏幕帧发送耗时（含 TCP/TLS 写出与等待响应）。
    pub fn record_send_elapsed(&mut self, elapsed: Duration) {
        self.send_elapsed += elapsed;
        self.send_frames = self.send_frames.saturating_add(1);
    }

    /// 要求下一帧编码为关键帧（IDR），返回是否真正排入请求。
    ///
    /// 由 UDP 接收侧触发：对端判定某帧丢失或主动请求时，只有重新编一个
    /// 关键帧才能让解码器恢复参考链。节流器里已经有在途请求时返回 `false`，
    /// 避免连续多个 IDR 请求把码率瞬间打爆；此时不发新请求也不会丢画面，
    /// 因为上一帧关键帧已经在编码管线里。
    ///
    /// 注意：这里只置「请求」标志，真正变成关键帧要等下一次 `pump()`
    /// 从编码器取到码流时；本函数不阻塞、不等待。
    pub fn force_keyframe(&mut self) -> bool {
        if self.throttle.force() {
            self.encoder.request_keyframe();
            // 记录「IDR 在途」：编码器吐出关键帧前，背压判据不拦提交。
            let now_us = self.started.elapsed().as_micros() as u64;
            self.keyframe_requested = true;
            self.keyframe_requested_at_us = Some(now_us);
            true
        } else {
            false
        }
    }

    /// 返回当前用户配置的最大输出高度（像素）；`None` 表示原生分辨率。
    pub fn max_output_height(&self) -> Option<u32> {
        self.max_output_height
    }

    /// 运行中热切换最大输出高度上限（例如 原画 / 1080p / 720p）。
    ///
    /// DXGI 路径直接在 GPU VideoProcessor 重建缩放输出并补发 IDR；
    /// 保持 UDP 通道与帧序号不断流。
    pub fn set_max_output_height(
        &mut self,
        max_height: Option<u32>,
    ) -> Result<(), ScreenStreamError> {
        if self.max_output_height == max_height {
            return Ok(());
        }
        self.max_output_height = max_height;
        self.current_resolution_tier = ResolutionTier::Native;
        let result = self.rebuild_converter_at_resolution(ResolutionTier::Native);
        if result.is_ok() {
            self.throughput_resolution_cap = None;
            self.throughput_limited_windows = 0;
        }
        result
    }

    /// 编码器是否已准备好接收下一帧。
    ///
    /// 推流节拍用它决定要不要提前结束睡眠：硬件编码器每隔 20~30 ms 才
    /// 释放一个输入缓冲，固定睡眠会把这段等待量化成整个帧间隔。
    pub fn needs_input(&self) -> bool {
        self.encoder.needs_input()
    }

    /// 当前是否走硬件编码。
    pub fn is_hardware(&self) -> bool {
        self.encoder.is_hardware()
    }

    /// 编码器名称（硬件驱动名或软件 MFT 名）。
    pub fn encoder_name(&self) -> &str {
        self.encoder.encoder_name()
    }

    /// 采集宽度，单位像素（旋转后）。
    pub fn width(&self) -> u32 {
        self.converter.width()
    }

    /// 采集高度，单位像素（旋转后）。
    pub fn height(&self) -> u32 {
        self.converter.height()
    }

    /// 当前编码码率，单位 bit/s。
    pub fn bitrate_bps(&self) -> u32 {
        self.current_bitrate_bps
    }

    /// 当前采集的显示器下标（0=主屏，1..N=副屏）。
    pub fn monitor_index(&self) -> u8 {
        self.capture.monitor_index()
    }

    /// 当前目标机检测到的显示器总数（至少为 1）。
    pub fn monitor_count(&self) -> u8 {
        self.capture.monitor_count()
    }

    /// 运行中热切换采集的显示器（0=主屏，1..N=副屏），并同步刷新鼠标坐标映射区域。
    pub fn set_monitor_index(&mut self, monitor_index: u8) -> Result<(), ScreenStreamError> {
        if self.monitor_index == monitor_index {
            return Ok(());
        }
        let previous = self.monitor_index;
        self.monitor_index = monitor_index;
        let force_software = !self.encoder.is_hardware();
        if let Err(error) = self.rebuild_pipeline(force_software) {
            self.monitor_index = previous;
            return Err(error);
        }
        self.current_bitrate_bps = recommended_bitrate_bps(
            self.converter.width(),
            self.converter.height(),
            self.target_fps,
        );
        self.throughput_resolution_cap = None;
        self.throughput_limited_windows = 0;
        info!(
            previous_monitor = previous,
            monitor_index = self.monitor_index,
            monitor_count = self.monitor_count(),
            width = self.converter.width(),
            height = self.converter.height(),
            "屏幕流已热切换显示器"
        );
        Ok(())
    }
}

impl Drop for ScreenStreamer {
    fn drop(&mut self) {
        // 停止推流后清空活动显示器矩形，避免后续单点输入被旧屏幕区域约束。
        crate::dispatch::input::set_active_monitor_rect(None);
    }
}

/// 调试输出只暴露尺寸与编码器类型，不打印 COM 指针。
///
/// SpecterAgent 派生了 Debug，推流字段必须可打印；直接展开 DXGI/MF
/// 对象既没有可读信息，也可能把内部指针写进日志。
impl std::fmt::Debug for ScreenStreamer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenStreamer")
            .field("width", &self.converter.width())
            .field("height", &self.converter.height())
            .field("hardware", &self.encoder.is_hardware())
            .field("encoder", &self.encoder.encoder_name())
            .field("resolution", &self.current_resolution_tier.name())
            .finish()
    }
}

/// 屏幕流管道错误。
#[derive(Debug, thiserror::Error)]
pub enum ScreenStreamError {
    /// 采集器初始化或抓帧失败（DXGI 路径）。
    #[error("桌面采集失败：{0}")]
    Capture(#[from] DxgiCaptureError),

    /// WGC 采集失败（WinRT / D3D11 / 尺寸）。
    #[error("WGC 采集失败：{0}")]
    WgcCapture(#[from] WgcCaptureError),

    /// GDI 兜底采集失败（BitBlt / GetDIBits）。
    #[error("GDI 兜底采集失败：{0}")]
    GdiCapture(#[from] GdiCaptureError),

    /// 兜底用的 D3D11 WARP 设备创建失败。
    #[error("创建 D3D11 WARP 设备失败：{message}")]
    WarpDevice {
        /// 最后一次创建尝试的错误文本，含 HRESULT。
        message: String,
    },

    /// 转换器初始化失败。
    #[error("创建 NV12 转换器失败：{0}")]
    ConverterCreate(#[from] Nv12ConverterError),

    /// CPU 版转换器初始化失败。
    #[error("创建 CPU NV12 转换器失败：{0}")]
    CpuConverterCreate(#[from] Nv12CpuError),

    /// 编码器初始化失败。
    #[error("创建 H.264 编码器失败：{0}")]
    EncoderCreate(#[from] MfEncoderError),

    /// 单帧颜色转换失败（GPU 路径）。
    #[error("BGRA 转 NV12 失败：{0}")]
    Convert(#[source] Nv12ConverterError),

    /// 单帧颜色转换失败（CPU 兜底路径）。
    #[error("CPU BGRA 转 NV12 失败：{0}")]
    CpuConvert(#[source] Nv12CpuError),

    /// 编码器拒绝接收输入（非背压类错误）。
    #[error("提交编码帧失败：{0}")]
    Submit(#[source] MfEncoderError),

    /// 编码器取码流失败。
    #[error("读取编码输出失败：{0}")]
    Poll(#[source] MfEncoderError),

    /// 转换器类型与采集后端不匹配（内部状态不一致）。
    #[error("转换器模式不匹配：期望 {expected}，实际 {actual}")]
    ConverterMode {
        /// 调用方期望的转换器类型。
        expected: &'static str,
        /// 当前实际持有的类型。
        actual: &'static str,
    },

    /// 转换器返回了槽位下标，但对应纹理不存在（内部状态不一致）。
    #[error("转换器没有返回槽位 {slot} 的输出纹理")]
    MissingConvertedTexture {
        /// 转换器返回的槽位下标。
        slot: usize,
    },
}

impl ScreenStreamError {
    /// 是否为「桌面复制会话暂时不可用」这一类可恢复错误。
    ///
    /// 锁屏、RDP 断连、UAC 安全桌面切走时，DXGI 会先报 `ACCESS_LOST`，
    /// 重绑失败后的下一拍则报 `SessionUnavailable`。这两类都必须交给
    /// [`ScreenStreamer::handle_access_lost`] 做指数退避，不能计入
    /// `screen_bridge` 的连续失败阈值。
    pub fn is_recoverable_capture_session(&self) -> bool {
        matches!(self, Self::Capture(DxgiCaptureError::SessionUnavailable))
    }

    /// 是否为 GPU 设备丢失/暂停/驱动重置类错误，需要整条图形管线重建。
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::Capture(error) => error.is_device_lost(),
            Self::Convert(error) => error.is_device_lost(),
            Self::Submit(error) => error.is_device_lost(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // 首帧复送最小间隔只在测试里取值，放在此处避免 lib 构建未使用告警。
    use super::super::stream_idle::INITIAL_REPEAT_INTERVAL_MS;
    // 180° 只在旋转测试里用；放在此处避免 lib 构建出现未使用导入告警。
    use windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_ROTATE180;

    /// 构造一段假码流，只验证字段映射，不碰 DXGI。
    fn sample_packet(keyframe: bool) -> EncodedPacket {
        EncodedPacket {
            data: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0xAA],
            timestamp_100ns: 123,
            duration_100ns: 333_333,
            keyframe,
        }
    }

    /// 无发送失败、无关键帧在途：正常提交。
    #[test]
    fn backpressure_not_triggered_without_failures() {
        assert!(!ScreenStreamer::should_skip_submit(0, false));
        // 差 1 个未达阈值也不能跳过，避免单包抖动造成不必要丢帧。
        assert!(!ScreenStreamer::should_skip_submit(
            SEND_FAILURE_BACKPRESSURE_DATAGRAMS - 1,
            false
        ));
    }

    /// 达到阈值且无关键帧在途：跳过本次提交。
    #[test]
    fn backpressure_skips_submit_at_threshold() {
        assert!(ScreenStreamer::should_skip_submit(SEND_FAILURE_BACKPRESSURE_DATAGRAMS, false));
        assert!(ScreenStreamer::should_skip_submit(
            SEND_FAILURE_BACKPRESSURE_DATAGRAMS + 50,
            false
        ));
    }

    /// 关键帧在途时即使背压很深也必须提交，否则接收端永远等不到 IDR。
    #[test]
    fn backpressure_never_blocks_pending_keyframe() {
        assert!(!ScreenStreamer::should_skip_submit(
            SEND_FAILURE_BACKPRESSURE_DATAGRAMS * 10,
            true
        ));
    }

    /// 吞吐判据：2 秒窗口 30 fps，低于 15 fps 不算健康。
    #[test]
    fn throughput_requires_half_of_target_fps() {
        let two_secs = BITRATE_EVAL_INTERVAL;
        // 15 fps 是边界：刚好达标。
        assert!(throughput_is_healthy(DEFAULT_FPS as u64, two_secs, DEFAULT_FPS));
        // 差一帧就不算什么健康，避免边界抖动导致计数忽上忽下。
        assert!(!throughput_is_healthy(DEFAULT_FPS as u64 - 1, two_secs, DEFAULT_FPS));
        // 生产事故现场 3 fps：必须判为不健康。
        assert!(!throughput_is_healthy(6, two_secs, DEFAULT_FPS));
        // 零长度窗口无法判断，一律按不健康处理。
        assert!(!throughput_is_healthy(0, Duration::ZERO, DEFAULT_FPS));
    }

    /// 升档冷却：重建后 30 秒内不许升，满 30 秒才放行。
    #[test]
    fn adaptive_raise_waits_for_rebuild_cooldown() {
        let rebuilt_at = Instant::now();
        assert!(!adaptive_raise_ready(rebuilt_at, rebuilt_at));
        assert!(!adaptive_raise_ready(rebuilt_at, rebuilt_at + ENCODER_REBUILD_MIN_INTERVAL / 2));
        assert!(adaptive_raise_ready(rebuilt_at, rebuilt_at + ENCODER_REBUILD_MIN_INTERVAL));
    }

    /// 只有「画面持续更新且出帧低于目标 90%」才算吞吐受限。
    #[test]
    fn throughput_limited_requires_busy_source_and_low_output() {
        let two_secs = BITRATE_EVAL_INTERVAL;
        // 60fps 目标 2 秒要求 120 帧，90% 线是 108 帧；43fps（86 帧）必须触发。
        assert!(throughput_is_limited(86, 86, 0, two_secs, 60));
        assert!(throughput_is_limited(107, 86, 0, two_secs, 60));
        assert!(!throughput_is_limited(108, 86, 0, two_secs, 60));

        // 源画面只更新 30fps（成功/无变化各半）不是编码器产能问题。
        assert!(!throughput_is_limited(30, 30, 30, two_secs, 60));
        // 桌面静止或没有抓帧样本时不能误判。
        assert!(!throughput_is_limited(10, 0, 100, two_secs, 60));
        assert!(!throughput_is_limited(0, 0, 0, two_secs, 60));
        assert!(!throughput_is_limited(0, 100, 0, Duration::ZERO, 60));
    }

    /// 吞吐受限连续满窗口数才降档，且降档后 cap 阻止自动升回失败档位。
    #[test]
    fn throughput_downgrade_requires_consecutive_windows_and_honors_cap() {
        let clean = clean_window();
        assert_eq!(
            ScreenStreamer::plan_resolution_change_with_throughput(
                ResolutionTier::Native,
                clean,
                0,
                false,
                RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS - 1,
            ),
            None
        );
        assert_eq!(
            ScreenStreamer::plan_resolution_change_with_throughput(
                ResolutionTier::Native,
                clean,
                0,
                false,
                RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS,
            ),
            Some(ResolutionTier::P900)
        );
        assert_eq!(
            ScreenStreamer::plan_resolution_change_with_throughput(
                ResolutionTier::P900,
                clean,
                0,
                false,
                RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS,
            ),
            Some(ResolutionTier::P720)
        );
        assert_eq!(
            ScreenStreamer::plan_resolution_change_with_throughput(
                ResolutionTier::P720,
                clean,
                0,
                false,
                RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS,
            ),
            None
        );

        assert!(resolution_raise_allowed(ResolutionTier::P900, Some(ResolutionTier::P900)));
        assert!(!resolution_raise_allowed(ResolutionTier::Native, Some(ResolutionTier::P900)));
        assert!(resolution_raise_allowed(ResolutionTier::Native, None));
    }

    /// 档位高低序：Native > 900p > 720p，用于区分升档与降档。
    #[test]
    fn resolution_tier_rank_orders_by_quality() {
        assert!(ResolutionTier::Native.quality_rank() > ResolutionTier::P900.quality_rank());
        assert!(ResolutionTier::P900.quality_rank() > ResolutionTier::P720.quality_rank());
    }

    /// 构造一个没有压力的干净窗口。
    fn clean_window() -> BitrateWindow {
        BitrateWindow { send_failures: 0, dropped_frames: 0, backpressure_skips: 0 }
    }

    /// 发送失败达到背压阈值：按 0.7 快降。
    #[test]
    fn bitrate_lowers_on_transport_pressure() {
        let window = BitrateWindow {
            send_failures: SEND_FAILURE_BACKPRESSURE_DATAGRAMS,
            dropped_frames: 0,
            backpressure_skips: 0,
        };
        let next = ScreenStreamer::plan_bitrate_change(8_000_000, window, 0)
            .expect("有压力时必须给出更低的码率");
        assert_eq!(next, 5_600_000);
    }

    /// 队列丢帧与背压跳过同样算压力，即使发送失败为 0。
    #[test]
    fn bitrate_lowers_on_queue_drop_or_backpressure_skip() {
        let dropped = BitrateWindow { send_failures: 0, dropped_frames: 3, backpressure_skips: 0 };
        assert_eq!(ScreenStreamer::plan_bitrate_change(8_000_000, dropped, 0), Some(5_600_000));

        let skipped = BitrateWindow { send_failures: 0, dropped_frames: 0, backpressure_skips: 1 };
        assert_eq!(ScreenStreamer::plan_bitrate_change(8_000_000, skipped, 0), Some(5_600_000));
    }

    /// 降码率必须夹在下限，且已在下限时不再变化。
    #[test]
    fn bitrate_never_drops_below_minimum() {
        let pressure = BitrateWindow {
            send_failures: SEND_FAILURE_BACKPRESSURE_DATAGRAMS,
            dropped_frames: 0,
            backpressure_skips: 0,
        };
        // 下限 + 50 万按 0.7 降到 140 万，必须被夹回下限（+100 万会降到 175 万，仍在限内，测不出夹取）。
        assert_eq!(
            ScreenStreamer::plan_bitrate_change(SCREEN_MIN_BITRATE_BPS + 500_000, pressure, 0),
            Some(SCREEN_MIN_BITRATE_BPS)
        );
        assert_eq!(ScreenStreamer::plan_bitrate_change(SCREEN_MIN_BITRATE_BPS, pressure, 0), None);
    }

    /// 干净窗口不足两个时不升码率。
    #[test]
    fn bitrate_raise_requires_two_clean_windows() {
        assert_eq!(ScreenStreamer::plan_bitrate_change(8_000_000, clean_window(), 1), None);
        assert_eq!(
            ScreenStreamer::plan_bitrate_change(8_000_000, clean_window(), 2),
            Some(8_800_000)
        );
    }

    /// 中性窗口（有失败但未达阈值）不升不降。
    #[test]
    fn bitrate_holds_on_neutral_window() {
        let neutral = BitrateWindow {
            send_failures: SEND_FAILURE_BACKPRESSURE_DATAGRAMS - 1,
            dropped_frames: 0,
            backpressure_skips: 0,
        };
        assert_eq!(ScreenStreamer::plan_bitrate_change(8_000_000, neutral, 5), None);
    }

    /// 升码率必须夹在上限，且已在上限时不再变化。
    #[test]
    fn bitrate_never_raises_above_maximum() {
        assert_eq!(
            ScreenStreamer::plan_bitrate_change(
                SCREEN_MAX_BITRATE_BPS - 500_000,
                clean_window(),
                2
            ),
            Some(SCREEN_MAX_BITRATE_BPS)
        );
        assert_eq!(
            ScreenStreamer::plan_bitrate_change(SCREEN_MAX_BITRATE_BPS, clean_window(), 2),
            None
        );
    }

    /// 构造一个有压力的窗口（发送失败达到背压阈值）。
    fn pressure_window() -> BitrateWindow {
        BitrateWindow {
            send_failures: SEND_FAILURE_BACKPRESSURE_DATAGRAMS,
            dropped_frames: 0,
            backpressure_skips: 0,
        }
    }

    /// 码率已在下限且有压力：降一档分辨率。
    #[test]
    fn resolution_lowers_when_pressured_at_min_bitrate() {
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::Native,
                pressure_window(),
                0,
                true
            ),
            Some(ResolutionTier::P900)
        );
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::P900,
                pressure_window(),
                0,
                true
            ),
            Some(ResolutionTier::P720)
        );
    }

    /// 已经在最低档：再降没有档位可去，必须返回 None 而不是死循环。
    #[test]
    fn resolution_never_drops_below_lowest_tier() {
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::P720,
                pressure_window(),
                0,
                true
            ),
            None
        );
    }

    /// 升分辨率必须连续攒够 6 个干净窗口，第 5 个仍然不动。
    #[test]
    fn resolution_raise_requires_six_clean_windows() {
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::P720,
                clean_window(),
                RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE - 1,
                false
            ),
            None
        );
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::P720,
                clean_window(),
                RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE,
                false
            ),
            Some(ResolutionTier::P900)
        );
        // 已到原生档位时升档无处可去。
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::Native,
                clean_window(),
                RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE,
                false
            ),
            None
        );
    }

    /// 中性窗口（有失败但未达阈值）既不算压力也不算干净，不升不降。
    #[test]
    fn resolution_holds_on_neutral_window() {
        let neutral = BitrateWindow {
            send_failures: SEND_FAILURE_BACKPRESSURE_DATAGRAMS - 1,
            dropped_frames: 0,
            backpressure_skips: 0,
        };
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::Native,
                neutral,
                RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE,
                true
            ),
            None
        );
    }

    /// 码率还有下降余量时不动分辨率：先让码率去扛压力。
    #[test]
    fn resolution_does_not_drop_when_bitrate_has_headroom() {
        assert_eq!(
            ScreenStreamer::plan_resolution_change(
                ResolutionTier::Native,
                pressure_window(),
                0,
                false
            ),
            None
        );
    }

    /// 缩放结果必须对齐偶数、夹在合理范围，并且不低于可读性下限。
    #[test]
    fn resolution_scaled_dimensions_stay_even_and_clamped() {
        // 1080p 标准比例。
        assert_eq!(scale_dimensions(1920, 1080, ResolutionTier::Native), (1920, 1080));
        assert_eq!(scale_dimensions(1920, 1080, ResolutionTier::P900), (1600, 900));
        assert_eq!(scale_dimensions(1920, 1080, ResolutionTier::P720), (1280, 720));

        // 奇数输入先对齐偶数，不能把 NV12 的色度平面切断。
        let (odd_width, odd_height) = scale_dimensions(1367, 769, ResolutionTier::Native);
        assert_eq!((odd_width, odd_height), (1366, 768));
        assert_eq!(odd_width % 2, 0);
        assert_eq!(odd_height % 2, 0);

        // 小屏（1366x768）降到 720p 后高度只剩 512，必须抬回 640，
        // 宽度按同一比例回算，避免画面被垂直拉伸。
        let (small_width, small_height) = scale_dimensions(1366, 768, ResolutionTier::P720);
        assert_eq!(small_height, RESOLUTION_MIN_HEIGHT_PX);
        assert_eq!(small_width, 1138);
        assert_eq!(small_width % 2, 0);
    }

    /// 90°/270° 旋转会让宽高互换，缩放前必须先换基准尺寸。
    #[test]
    fn resolution_rotation_swaps_dimensions_only_for_quarter_turns() {
        assert!(rotation_swaps_dimensions(DXGI_MODE_ROTATION_ROTATE90));
        assert!(rotation_swaps_dimensions(DXGI_MODE_ROTATION_ROTATE270));
        assert!(!rotation_swaps_dimensions(DXGI_MODE_ROTATION_IDENTITY));
        assert!(!rotation_swaps_dimensions(DXGI_MODE_ROTATION_ROTATE180));
    }

    /// 会话不可用必须被识别为可恢复，避免误触发 agent 的停流阈值。
    #[test]
    fn session_unavailable_is_recoverable() {
        let session = ScreenStreamError::Capture(DxgiCaptureError::SessionUnavailable);
        assert!(session.is_recoverable_capture_session());

        let unrelated = ScreenStreamError::Capture(DxgiCaptureError::Incomplete("test"));
        assert!(!unrelated.is_recoverable_capture_session());
    }

    /// GPU 设备丢失类错误要从普通采集/转换错误里识别出来，走整链重建。
    #[test]
    fn gpu_device_lost_errors_are_classified() {
        let removed = || {
            windows::core::Error::from_hresult(
                windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED,
            )
        };
        let capture = ScreenStreamError::Capture(DxgiCaptureError::DeviceLost(removed()));
        assert!(capture.is_device_lost());
        assert!(!capture.is_recoverable_capture_session());

        let convert = ScreenStreamError::Convert(Nv12ConverterError::Blt(removed()));
        assert!(convert.is_device_lost());

        let unrelated = ScreenStreamError::Capture(DxgiCaptureError::Incomplete("test"));
        assert!(!unrelated.is_device_lost());
    }

    #[test]
    fn packet_to_screen_frame_maps_keyframe_flag() {
        let frame = packet_to_screen_frame(7, 42, sample_packet(true), true);
        assert_eq!(frame.frame_seq, 7);
        assert_eq!(frame.capture_ts_us, 42);
        assert!(frame.flags.is_keyframe());
        assert_eq!(frame.flags.is_hardware_encoder(), Some(true));
        assert_eq!(frame.fragment_index, 0);
        assert_eq!(frame.fragment_total, 1);
        assert_eq!(frame.payload, sample_packet(true).data);
    }

    #[test]
    fn packet_to_screen_frame_maps_non_keyframe_flag() {
        let frame = packet_to_screen_frame(8, 43, sample_packet(false), false);
        assert!(!frame.flags.is_keyframe());
        assert_eq!(frame.flags.is_hardware_encoder(), Some(false));
    }

    /// WGC 链路的端到端冒烟测试：WGC 抓屏 → CPU NV12 → H.264。
    ///
    /// 默认忽略：需要真实桌面与 WGC 支持，由人工在目标机上执行：
    /// `cargo test -p specter --lib wgc_capture_path_smoke -- --ignored --test-threads=1`
    #[test]
    #[ignore = "需要真实桌面与 WGC 支持，手动在目标机运行"]
    fn wgc_capture_path_smoke() {
        // SAFETY: 测试进程单线程运行，设置的环境变量只影响本进程后续调用。
        unsafe {
            std::env::set_var("SPECTER_SCREEN_CAPTURE", "wgc");
            std::env::set_var("SPECTER_SCREEN_SOFTWARE", "1");
        }

        let mut streamer = ScreenStreamer::new().expect("WGC 管道应创建成功");
        assert_eq!(streamer.width() % 2, 0, "宽度必须是偶数");
        assert_eq!(streamer.height() % 2, 0, "高度必须是偶数");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut frames = 0usize;
        while Instant::now() < deadline && frames == 0 {
            frames += streamer.pump(0).expect("pump 不应失败").len();
            std::thread::sleep(Duration::from_millis(33));
        }

        // SAFETY: 同 set_var；清掉变量，避免影响同进程里的其他测试。
        unsafe {
            std::env::remove_var("SPECTER_SCREEN_CAPTURE");
            std::env::remove_var("SPECTER_SCREEN_SOFTWARE");
        }
        assert!(frames > 0, "5 秒内没有产出任何 H.264 帧");
    }

    /// DXGI + 硬件编码器的端到端冒烟测试：抓屏 → GPU NV12 → 硬件 H.264。
    ///
    /// 默认忽略：需要真实桌面、DXGI 与硬件编码器。默认即尝试零拷贝直通
    /// （可用 `SPECTER_SCREEN_CPU_INPUT=1` 强制回读对照）。
    /// `cargo test -p specter --lib dxgi_hardware_path_smoke -- --ignored --test-threads=1 --nocapture`
    #[test]
    #[ignore = "需要真实桌面、DXGI 与硬件编码器，手动在目标机运行"]
    fn dxgi_hardware_path_smoke() {
        /// 冒烟测试目标帧率：按生产默认 60fps 档验证零拷贝管道吞吐。
        const SMOKE_TARGET_FPS: u32 = 60;
        /// 与生产推流线程一致的高精度定时器周期，单位毫秒。
        const SMOKE_TIMER_PERIOD_MS: u32 = 1;
        /// 采集等待上限，单位毫秒；与生产 `STREAM_ACQUIRE_WAIT_MS_MAX` 对齐。
        const SMOKE_ACQUIRE_WAIT_MAX_MS: u32 = 100;
        /// 编码器忙且本拍无输出时的短轮询间隔，单位毫秒；对齐生产推流线程。
        const SMOKE_ENCODER_BUSY_POLL_MS: u64 = 3;
        /// 冒烟测试默认时长，单位秒；可用 `SPECTER_SMOKE_SECS` 缩短调试实验。
        const SMOKE_DEFAULT_SECS: u64 = 12;

        let smoke_secs = std::env::var("SPECTER_SMOKE_SECS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|value| (1..=60).contains(value))
            .unwrap_or(SMOKE_DEFAULT_SECS);
        let busy_poll_ms = std::env::var("SPECTER_TEST_BUSY_POLL_MS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|value| (1..=20).contains(value))
            .unwrap_or(SMOKE_ENCODER_BUSY_POLL_MS);

        let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).try_init();
        // SAFETY: 测试进程单线程运行，清理可能影响默认 DXGI 硬件路径的环境变量。
        // 保留 `SPECTER_SCREEN_CPU_INPUT`，便于手动设置该变量对照验证回读兜底路径。
        unsafe {
            std::env::remove_var("SPECTER_SCREEN_CAPTURE");
            std::env::remove_var("SPECTER_SCREEN_SOFTWARE");
        }
        // 模拟生产推流线程：请求 1 ms 定时器粒度，否则 Windows 默认 15.6 ms
        // 粒度会把 60fps 的 16.7 ms 节拍拖成 ~17 ms 甚至 31 ms。
        // SAFETY: timeBeginPeriod 只接收整数周期，不持有指针。
        let _ = unsafe { windows::Win32::Media::timeBeginPeriod(SMOKE_TIMER_PERIOD_MS) };

        // 1080p 档：按高度上限等比缩放，保持偶数对齐。
        let mut streamer = ScreenStreamer::new_with_options(SMOKE_TARGET_FPS, Some(1080))
            .expect("DXGI 硬件管道应创建成功");
        let started_zero_copy = streamer.encoder.is_zero_copy_hardware();
        let encoder_name = streamer.encoder.encoder_name().to_owned();
        let interval = Duration::from_micros(1_000_000 / u64::from(SMOKE_TARGET_FPS));
        let acquire_wait_ms =
            interval.as_millis().clamp(1, u128::from(SMOKE_ACQUIRE_WAIT_MAX_MS)) as u32;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(smoke_secs);
        // 测试构建：可选在开流前预扩容若干槽位，配合缩短的缩容间隔验证空闲回收。
        if let Some(extra_slots) = std::env::var("SPECTER_TEST_PREGROW_SLOTS")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|count| (1..=10).contains(count))
        {
            for _ in 0..extra_slots {
                if streamer.converter.grow_slot().expect("预扩容不应失败").is_none() {
                    break;
                }
            }
            streamer.last_pool_growth_at = Some(Instant::now());
        }
        let mut next_tick = started;
        let mut frames = 0usize;
        let mut bytes_out = 0u64;
        // 可选诊断：运行到一半时热切码率，验证在线码控是否生效。
        let step_bitrate_bps = std::env::var("SPECTER_SMOKE_STEP_BITRATE_BPS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .filter(|value| *value > 0);
        let step_at = started + Duration::from_secs(smoke_secs / 2);
        let mut step_applied = false;
        while Instant::now() < deadline {
            if !step_applied
                && let Some(bps) = step_bitrate_bps
                && Instant::now() >= step_at
            {
                let ok = streamer.encoder.update_bitrate(bps);
                eprintln!(
                    "DXGI_SMOKE_STEP bitrate_bps={bps} ok={ok} at_ms={}",
                    started.elapsed().as_millis()
                );
                step_applied = true;
            }
            let tick_frames = streamer.pump(acquire_wait_ms).expect("pump 不应失败");
            let tick_frame_count = tick_frames.len();
            frames += tick_frame_count;
            for frame in &tick_frames {
                bytes_out = bytes_out.saturating_add(frame.payload.len() as u64);
            }
            let after_pump = Instant::now();
            let wait = if tick_frame_count == 0 && !streamer.needs_input() {
                // 编码器只差几毫秒就绪时短轮询，但保留原帧截止相位，
                // 不因为忙等把后续帧的 next_tick 整体向后推。
                Duration::from_millis(busy_poll_ms)
            } else {
                next_tick += interval;
                if next_tick < after_pump {
                    next_tick = after_pump;
                }
                next_tick.saturating_duration_since(after_pump)
            };
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        // SAFETY: 与上面的 timeBeginPeriod 成对调用。
        let _ = unsafe { windows::Win32::Media::timeEndPeriod(SMOKE_TIMER_PERIOD_MS) };
        let elapsed = started.elapsed();
        let avg_bps = if elapsed.as_secs_f64() > 0.0 {
            bytes_out as f64 * 8.0 / elapsed.as_secs_f64()
        } else {
            0.0
        };
        eprintln!(
            "DXGI_SMOKE encoder={encoder_name} target_fps={SMOKE_TARGET_FPS} started_zero_copy={started_zero_copy} final_zero_copy={} force_cpu_fallback={} size={}x{} slots={} captured={} no_change={} idle_reused={} submitted={} emitted={} packets={} empty={} garbage={} frames_out={} rejected={} bytes_out={} avg_bps={avg_bps:.0} elapsed={:?}",
            streamer.encoder.is_zero_copy_hardware(),
            streamer.force_cpu_input_hardware,
            streamer.width(),
            streamer.height(),
            streamer.converter.slot_count(),
            streamer.captured_frames,
            streamer.no_change_calls,
            streamer.idle_reused,
            streamer.encoder.frames_submitted(),
            streamer.encoder.packets_emitted(),
            streamer.emitted_packets,
            streamer.encoder.empty_outputs(),
            streamer.encoder.garbage_outputs(),
            frames,
            streamer.submit_rejected,
            bytes_out,
            elapsed
        );
        assert!(frames > 0, "12 秒内没有产出任何 H.264 帧");
    }

    /// GDI 兜底链路的端到端冒烟测试：抓屏 → CPU NV12 → H.264。
    ///
    /// 默认忽略：需要真实桌面、D3D11 运行库和可用的软件编码器，
    /// 由人工在目标机上执行：
    /// `cargo test -p specter --lib gdi_capture_path_smoke -- --ignored --test-threads=1`
    #[test]
    #[ignore = "需要真实桌面与 D3D11 设备，手动在目标机运行"]
    fn gdi_capture_path_smoke() {
        // SAFETY: 测试进程单线程运行，设置的环境变量只影响本进程后续调用。
        unsafe {
            std::env::set_var("SPECTER_SCREEN_CAPTURE", "gdi");
            std::env::set_var("SPECTER_SCREEN_SOFTWARE", "1");
        }

        let mut streamer = ScreenStreamer::new().expect("GDI 兜底管道应创建成功");
        assert_eq!(streamer.width() % 2, 0, "宽度必须是偶数");
        assert_eq!(streamer.height() % 2, 0, "高度必须是偶数");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut frames = 0usize;
        while Instant::now() < deadline && frames == 0 {
            frames += streamer.pump(0).expect("pump 不应失败").len();
            std::thread::sleep(Duration::from_millis(33));
        }

        // SAFETY: 同 set_var；清掉变量，避免影响同进程里的其他测试。
        unsafe {
            std::env::remove_var("SPECTER_SCREEN_CAPTURE");
            std::env::remove_var("SPECTER_SCREEN_SOFTWARE");
        }
        assert!(frames > 0, "5 秒内没有产出任何 H.264 帧");
    }

    /// 复送上限按后端分档：AMF 170 帧、其余 60 帧，且 AMF 档必须更宽。
    #[test]
    fn repeat_limit_tiers_by_encoder_backend() {
        assert_eq!(repeat_limit_for_encoder(true), AMF_REPEAT_LIMIT);
        assert_eq!(repeat_limit_for_encoder(false), H264_REPEAT_LIMIT);
        assert_eq!(AMF_REPEAT_LIMIT, 170);
        assert_eq!(H264_REPEAT_LIMIT, 60);
        assert!(AMF_REPEAT_LIMIT > H264_REPEAT_LIMIT);
    }

    /// 真实帧被编码器接收后，即使同一拍没拿到码流也必须打开复送窗口。
    ///
    /// 这里直接驱动节拍器复现 `settle_pending_submit` 的 Real 分支语义：
    /// 若按「有无输出」判定成功，静止桌面下窗口永远打不开。
    #[test]
    fn accepted_real_frame_opens_repeat_window_without_immediate_output() {
        let mut pacer = StaticRefreshPacer::with_repeat_limit(H264_REPEAT_LIMIT);
        let at = Instant::now();
        // 编码器已接收，但异步首帧在本拍还没有输出。
        pacer.on_frame_encoded(at, true);
        // 窗口打开后允许复送：窗口内第一次补送至少等 100 ms（rustdesk 同款）。
        let target_interval = Duration::from_millis(16);
        let first_repeat_at = at + Duration::from_millis(INITIAL_REPEAT_INTERVAL_MS);
        assert!(pacer.should_repeat(first_repeat_at, target_interval), "接收成功即应打开复送窗口");
        assert_eq!(pacer.repeat_limit(), H264_REPEAT_LIMIT);
    }

    /// 背压丢弃的真实帧不能改变节拍器状态：窗口保持关闭，也不会累计复送。
    #[test]
    fn rejected_real_frame_leaves_pacer_untouched() {
        let pacer = StaticRefreshPacer::new();
        assert_eq!(pacer.repeat_outputs(), 0);
        assert_eq!(pacer.repeat_limit(), H264_REPEAT_LIMIT);
    }

    /// 用户指定最大高度上限时等比压低高分屏并保持偶数对齐，不超过上限时原样返回。
    #[test]
    fn apply_max_height_cap_scales_and_aligns_nv12() {
        assert_eq!(apply_max_height_cap(3840, 2160, None), (3840, 2160));
        assert_eq!(apply_max_height_cap(3840, 2160, Some(1080)), (1920, 1080));
        assert_eq!(apply_max_height_cap(3840, 2160, Some(720)), (1280, 720));
        assert_eq!(apply_max_height_cap(3440, 1440, Some(1080)), (2580, 1080));
        assert_eq!(apply_max_height_cap(1920, 1080, Some(1080)), (1920, 1080));
        assert_eq!(apply_max_height_cap(1366, 768, Some(1080)), (1366, 768));
        assert_eq!(apply_max_height_cap(1920, 1080, Some(720)), (1280, 720));
    }

    /// 推荐初始码率随分辨率与帧率单调增长并落在合法上下界内。
    #[test]
    fn recommended_bitrate_scales_with_resolution_and_fps() {
        let p720_30 = recommended_bitrate_bps(1280, 720, 30);
        let p720_60 = recommended_bitrate_bps(1280, 720, 60);
        let p1080_60 = recommended_bitrate_bps(1920, 1080, 60);
        let p1080_90 = recommended_bitrate_bps(1920, 1080, 90);
        let p4k_60 = recommended_bitrate_bps(3840, 2160, 60);

        assert!(p720_30 >= SCREEN_MIN_BITRATE_BPS);
        assert!(p720_30 < p720_60);
        assert!(p720_60 < p1080_60);
        assert_eq!(p1080_60, DEFAULT_BITRATE_BPS);
        assert!(p1080_60 < p1080_90);
        assert!(p1080_90 <= p4k_60);
        assert_eq!(p4k_60, SCREEN_MAX_BITRATE_BPS);
    }

    /// 零拷贝槽位等待超时判定：未等待、刚等待不算超时，到达阈值才降级。
    #[test]
    fn slot_wait_timeout_triggers_only_after_threshold() {
        let now = Instant::now();
        assert!(!slot_wait_timed_out(None, now, ZERO_COPY_SLOT_STALL_TIMEOUT));
        assert!(!slot_wait_timed_out(
            Some(now),
            now + Duration::from_millis(500),
            ZERO_COPY_SLOT_STALL_TIMEOUT
        ));
        assert!(slot_wait_timed_out(
            Some(now),
            now + ZERO_COPY_SLOT_STALL_TIMEOUT,
            ZERO_COPY_SLOT_STALL_TIMEOUT
        ));
    }

    /// 脏包降级：首帧看累计，运行中途看连续垃圾数，单个坏样本不误判。
    #[test]
    fn zero_copy_garbage_fallback_covers_initial_and_midstream() {
        assert!(!zero_copy_garbage_should_fallback(0, 4, 4));
        assert!(zero_copy_garbage_should_fallback(0, 5, 5));
        assert!(!zero_copy_garbage_should_fallback(10, 100, 4));
        assert!(zero_copy_garbage_should_fallback(10, 100, 5));
    }

    /// 零拷贝重试退避按次数翻倍并在上限封顶。
    #[test]
    fn zero_copy_retry_delay_backs_off_and_caps() {
        assert_eq!(zero_copy_retry_delay(1), ZERO_COPY_RETRY_BASE_INTERVAL);
        assert_eq!(zero_copy_retry_delay(2), ZERO_COPY_RETRY_BASE_INTERVAL * 2);
        assert_eq!(zero_copy_retry_delay(100), ZERO_COPY_RETRY_MAX_INTERVAL);
    }

    /// 空闲缩池目标不能低于初始值，也不能回收当前静帧槽位。
    #[test]
    fn nv12_shrink_target_keeps_initial_and_last_slot() {
        assert_eq!(nv12_pool_shrink_target(4, 1, 0), 1);
        assert_eq!(nv12_pool_shrink_target(4, 1, 2), 3);
        assert_eq!(nv12_pool_shrink_target(2, 1, 5), 2);
    }
}
