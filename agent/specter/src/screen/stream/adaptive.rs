//! 屏幕流自适应码率、分辨率与编码前背压策略。
//!
//! 职责边界：
//! - 按当前输出分辨率/帧率计算初始码率与缩放尺寸；
//! - 按评估窗口聚合发送失败、队列丢帧、编码吞吐，决策降/升码率与分辨率档位；
//! - 维护编码前背压判断与用户最大输出高度上限。

use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::super::mf_encoder::DEFAULT_BITRATE_BPS;
use super::ScreenStreamError;
use super::ScreenStreamer;
use super::backends::CaptureBackend;

/// 单拍发送失败数据报数达到该值即判定链路背压，单位个。
///
/// 一次 1080p IDR 约 125 片；30 片失败（约 1/4）说明内核发送队列已满，
/// 继续编码只会烧 CPU/GPU 而帧注定丢掉。实测 2026-11：UDP 分支每帧
/// 入队后立刻冲刷，发件箱水位恒为 0，只有 `send_to` 的 `WouldBlock`
/// 计数能真实反映背压。
pub(super) const SEND_FAILURE_BACKPRESSURE_DATAGRAMS: u64 = 30;

/// 背压期间最长连续跳过提交的时间，单位微秒（1 秒）。
///
/// 超过这个时长仍处于背压，说明链路短期不会自愈；补一个 IDR，
/// 让接收端在链路恢复的第一时间重建参考链，不必等 5 秒周期兜底。
pub(super) const BACKPRESSURE_MAX_SKIP_US: u64 = 1_000_000;

/// 自适应码率下限，单位 bit/s（1.5 Mbps）。
///
/// 1080p30 H.264 低于这个码率时文字界面已经难以辨认，再降就失去远程
/// 操作价值；宁可少出几帧，也不能把画面压成马赛克。
pub(super) const SCREEN_MIN_BITRATE_BPS: u32 = 1_500_000;

/// 自适应码率上限，单位 bit/s（16 Mbps）。
///
/// 1080p60 动态画面在 16 Mbps 下保持清晰且不至于拖垮常规局域网/公网链路；
/// 链路出现丢包或背压时自适应码控会自动快速回落。
pub(super) const SCREEN_MAX_BITRATE_BPS: u32 = 16_000_000;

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
pub(super) fn recommended_bitrate_bps(width: u32, height: u32, fps: u32) -> u32 {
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
pub(super) const BITRATE_EVAL_INTERVAL: Duration = Duration::from_secs(2);

/// 连续多少个「干净窗口」才允许升码率。
///
/// 取 2（约 4 秒）：单个窗口没有失败可能只是链路暂时空闲，不足以
/// 证明还有带宽余量；连续两个干净窗口才升，避免升降来回震荡。
pub(super) const BITRATE_CLEAN_WINDOWS_BEFORE_RAISE: u8 = 2;

/// 编码器按新码率重建失败后的冷却时间。
///
/// 重建失败通常是编码器 MFT 初始化失败（设备移除、会话被系统回收），
/// 每 2 秒重试一次只会刷屏日志且没有成功可能，冷却 10 秒再试。
const BITRATE_REBUILD_FAILURE_COOLDOWN: Duration = Duration::from_secs(10);

/// NV12 纹理允许的最小边长，单位像素。
///
/// NV12 的色度平面宽高是亮度的一半，宽高必须是偶数且不能为 0；
/// 任何缩放结果都要先夹到这个下限再对齐偶数。
pub(super) const MIN_NV12_DIMENSION: u32 = 2;

/// 自适应分辨率的高度下限，单位像素（640）。
///
/// 1366x768 降到 640 高之后正文小字已经接近 8px，再低就认不出字了；
/// 远程操作的价值是「看得清」，不是「压得小」。
pub(super) const RESOLUTION_MIN_HEIGHT_PX: u32 = 640;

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
pub(super) const RESOLUTION_CLEAN_WINDOWS_BEFORE_RAISE: u8 = 6;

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
pub(super) const ENCODER_REBUILD_MIN_INTERVAL: Duration = Duration::from_secs(30);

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
pub(super) const RESOLUTION_THROUGHPUT_DOWNGRADE_WINDOWS: u8 = 3;

/// 自适应分辨率档位。
///
/// 只降「输出尺寸」，采集仍是原生桌面纹理：DXGI 复制不能改分辨率，
/// 缩小由视频处理器在 GPU 内做重采样，不额外拷贝显存。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResolutionTier {
    /// 原生分辨率，不做缩放（默认档位）。
    Native,
    /// 约 900p：1080p 桌面输出 900x506 级尺寸，像素量降约 31%。
    P900,
    /// 约 720p：最低档位，1080p 桌面输出 720x404 级尺寸，像素量降约 56%。
    P720,
}

impl ResolutionTier {
    /// 档位对应的缩放比例（分子, 分母）。原生档位为 1/1。
    pub(super) fn scale_ratio(self) -> (u32, u32) {
        match self {
            Self::Native => (1, 1),
            Self::P900 => (RESOLUTION_P900_NUM, RESOLUTION_P900_DEN),
            Self::P720 => (RESOLUTION_P720_NUM, RESOLUTION_P720_DEN),
        }
    }

    /// 下一档更低的分辨率；已经是最低档时返回 `None`。
    pub(super) fn next_lower(self) -> Option<Self> {
        match self {
            Self::Native => Some(Self::P900),
            Self::P900 => Some(Self::P720),
            Self::P720 => None,
        }
    }

    /// 下一档更高的分辨率；已经是原生档时返回 `None`。
    pub(super) fn next_higher(self) -> Option<Self> {
        match self {
            Self::Native => None,
            Self::P900 => Some(Self::Native),
            Self::P720 => Some(Self::P900),
        }
    }

    /// 画质高低序：数值越大分辨率越高（原生=2，900p=1，720p=0）。
    ///
    /// 只用于区分「升档」和「降档」：升档要过重建冷却，降档不需要。
    pub(super) fn quality_rank(self) -> u8 {
        match self {
            Self::P720 => 0,
            Self::P900 => 1,
            Self::Native => 2,
        }
    }

    /// 档位名称，只用于日志与调试输出。
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::P900 => "900p",
            Self::P720 => "720p",
        }
    }
}

/// 把边长对齐到 NV12 要求的偶数，并且不小于 2。
pub(super) fn align_nv12_dimension(value: u32) -> u32 {
    value.max(MIN_NV12_DIMENSION) & !1
}

/// 按用户指定的最大输出高度等比压低分辨率；原分辨率已不超过上限时原样返回。
///
/// 用于把 2K/4K 桌面在 GPU 视频处理器阶段直接降到 1080p / 720p，显著减少
/// 显存带宽、编码耗时与 UDP 分片数。
pub(super) fn apply_max_height_cap(width: u32, height: u32, max_height: Option<u32>) -> (u32, u32) {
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
pub(super) fn scale_dimensions(
    base_width: u32,
    base_height: u32,
    tier: ResolutionTier,
) -> (u32, u32) {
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

/// 窗口内编码吞吐是否达标。
///
/// 达标线 = 目标帧率 × `THROUGHPUT_HEALTHY_FRACTION` × 窗口秒数。
/// 低于这条线说明编码器没跟上输入节拍（预热、驱动降频、GPU 排队）；
/// 此时链路不会报任何错，把它当成「干净窗口」会让自适应逻辑升档重建，
/// 反而把帧率压得更低。
pub(super) fn throughput_is_healthy(encoded_delta: u64, window: Duration, target_fps: u32) -> bool {
    if window.is_zero() {
        return false;
    }
    let required = f64::from(target_fps) * THROUGHPUT_HEALTHY_FRACTION * window.as_secs_f64();
    encoded_delta as f64 >= required
}

/// 窗口内是否属于「画面有持续更新，但编码输出明显低于目标帧率」。
pub(super) fn throughput_is_limited(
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
pub(super) fn resolution_raise_allowed(tier: ResolutionTier, cap: Option<ResolutionTier>) -> bool {
    cap.is_none_or(|cap| tier.quality_rank() <= cap.quality_rank())
}

/// 自适应升档（升码率 / 升分辨率）是否已过重建冷却。
///
/// 编码器每次重建都要重新预热 3–5 秒，并强制一个原生分辨率 IDR；
/// 间隔太短的「升档」等于不停重启编码器。
pub(super) fn adaptive_raise_ready(last_rebuild_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_rebuild_at) >= ENCODER_REBUILD_MIN_INTERVAL
}

/// 一个码率评估窗口内的压力指标。
///
/// 全部取累计计数在窗口内的差值，避免长时间运行后早期数据稀释当前趋势。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct BitrateWindow {
    /// 窗口内 UDP 发送失败的数据报数。
    pub(super) send_failures: u64,
    /// 窗口内因队列满被丢弃的帧数。
    pub(super) dropped_frames: u64,
    /// 窗口内因链路背压跳过提交的拍数。
    pub(super) backpressure_skips: u64,
}

impl BitrateWindow {
    /// 是否有明确压力：任意发送失败达到背压阈值、队列丢帧或背压跳过。
    ///
    /// 只数「已经丢东西」的信号，不把轻微失败当成压力，避免码率
    /// 因为单个数据报抖动就下调。
    pub(super) fn is_pressured(&self) -> bool {
        self.backpressure_skips > 0
            || self.dropped_frames > 0
            || self.send_failures >= SEND_FAILURE_BACKPRESSURE_DATAGRAMS
    }

    /// 是否为干净窗口：完全没有发送失败，也没有丢帧/背压跳过。
    pub(super) fn is_clean(&self) -> bool {
        self.send_failures == 0 && self.dropped_frames == 0 && self.backpressure_skips == 0
    }
}

impl ScreenStreamer {
    /// 每个评估窗口同时决策「分辨率」与「码率」。
    ///
    /// 只在 UDP 通道提供发送失败测点时启用；窗口指标来自累计计数的差值，
    /// 所以重建后不需要清零累计值，只需要把评估基准前移。
    /// 顺序固定：先降分辨率（像素量一次降 20%~40%，比调码率更直接），
    /// 再在**新分辨率下**决定码率。分辨率重建成功后本窗口不再评估码率——
    /// 新编码器的码控还没跑过任何数据，立刻再调只会白重建一次。
    pub(super) fn evaluate_adaptation_if_due(&mut self) {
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
    pub(super) fn plan_resolution_change(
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
    pub(super) fn plan_resolution_change_with_throughput(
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

    /// 纯函数形式的码率决策：便于脱离 DXGI/MF 做单元测试。
    ///
    /// 有压力时按 `BITRATE_LOWER_FACTOR` 快降；连续
    /// `BITRATE_CLEAN_WINDOWS_BEFORE_RAISE` 个干净窗口才按
    /// `BITRATE_RAISE_FACTOR` 慢升；其余情况保持不动。
    pub(super) fn plan_bitrate_change(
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
    pub(super) fn should_skip_submit(send_failure_delta: u64, keyframe_requested: bool) -> bool {
        !keyframe_requested && send_failure_delta >= SEND_FAILURE_BACKPRESSURE_DATAGRAMS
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
}
