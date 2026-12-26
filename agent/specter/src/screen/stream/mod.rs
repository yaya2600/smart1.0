//! 屏幕流编码管道：采集 → NV12 转换 → H.264 编码 → 帧队列（S11）。
//!
//! 本模块只负责「把桌面变成可发送的 `ScreenFrame`」，不碰网络：
//! 主循环按目标帧间隔调一次 [`ScreenStreamer::pump`]，拿到帧后用自己的
//! 传输通道（legacy 回调或 ECDH 会话包）发出去。
//!
//! 模块拆分：
//! - `mod.rs`：`ScreenStreamer` 状态机、主循环 `pump()`、帧提交与统计；
//! - `adaptive.rs`：自适应码率/分辨率策略与编码前背压；
//! - `backends.rs`：DXGI / WGC / GDI 采集与 GPU / CPU NV12 转换封装；
//! - `recovery.rs`：零拷贝退避重试、NV12 池缩容、GPU/DXGI 丢失与管线重建。

mod adaptive;
mod backends;
mod recovery;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use red_cell_common::demon::{
    ScreenFrame, ScreenFrameQueue, ScreenKeyframeCause, ScreenKeyframeThrottle,
};
use tracing::{debug, info, warn};

use super::dxgi_capture::{CaptureOutcome, DxgiCaptureError};
use super::encoder::ScreenEncoder;
use super::gdi_capture::GdiCaptureError;
use super::mf_encoder::{DEFAULT_FPS, MfEncoderError};
use super::nv12_converter::{INITIAL_OUTPUT_SLOT_COUNT, Nv12ConverterError};
use super::nv12_cpu_converter::Nv12CpuError;
use super::stream_idle::{AMF_REPEAT_LIMIT, H264_REPEAT_LIMIT, StaticRefreshPacer};
use super::stream_rebuild::RebuildBackoff;
use super::stream_session::{SessionTransition, SessionWatch};
use super::wgc_capture::{WgcCaptureError, WgcOutcome};

use self::adaptive::{BACKPRESSURE_MAX_SKIP_US, ResolutionTier, recommended_bitrate_bps};
use self::backends::{
    CaptureBackend, FrameConverter, build_components, create_capture_backend,
    packet_to_screen_frame,
};
use self::recovery::{
    HARDWARE_STALL_TIMEOUT, RESUME_REBUILD_RETRY_INTERVAL, ZERO_COPY_SLOT_STALL_TIMEOUT,
    slot_wait_timed_out, zero_copy_garbage_should_fallback,
};

/// 统计日志间隔，单位秒。
///
/// 30 fps 下逐帧打日志会写满磁盘；5 秒一次足够看清 fps、丢帧和编码器状态。
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// 单次抓帧等待上限，单位毫秒。
///
/// 等待本身就是节拍源：等到新帧立刻返回，超时则复用上一帧。上限 100 ms
/// 保证停流、背压与关键帧请求都能及时得到处理；低帧率场景由外层补睡。
pub const MAX_ACQUIRE_WAIT_MS: u32 = 100;

/// DXGI 连续只返回「无变化」且尚未产出首帧时的自动降级等待，单位秒。
///
/// 实机出现过 DuplicateOutput 成功但 AcquireNextFrame 持续 WAIT_TIMEOUT、
/// 同刻 WGC 正常出帧的情况；超过该阈值改走 WGC/GDI，避免远程黑屏卡死。
const DXGI_NO_FRAME_FALLBACK_DELAY: Duration = Duration::from_secs(4);

/// 判断 DXGI 运行期零帧看门狗是否应当触发降级。
///
/// 只有尚未抓到首帧、连续无变化已满等待阈值、且距上次降级尝试超过退避间隔时
/// 才返回 `true`；纯函数便于单测覆盖。
fn dxgi_no_frame_fallback_due(
    captured_frames: u64,
    no_frame_since: Option<Instant>,
    now: Instant,
    last_fallback_at: Option<Instant>,
) -> bool {
    if captured_frames > 0 {
        return false;
    }
    let Some(since) = no_frame_since else {
        return false;
    };
    if now.saturating_duration_since(since) < DXGI_NO_FRAME_FALLBACK_DELAY {
        return false;
    }
    last_fallback_at
        .map(|at| now.saturating_duration_since(at) >= recovery::DXGI_FALLBACK_RETRY_INTERVAL)
        .unwrap_or(true)
}

/// 关键帧请求的最长等待时间，单位微秒（2 秒）。
///
/// 编码器可能因为驱动兼容性问题忽略 `request_keyframe`。若不设时限，
/// `keyframe_requested` 会永久为 true，编码前背压丢帧就永远不生效。
/// 30 fps 下 2 秒足够覆盖两次 IDR 编码，超过即视为请求失效。
const KEYFRAME_REQUEST_TIMEOUT_US: u64 = 2_000_000;

/// 把累计耗时换算成「每帧平均毫秒数」；计数为 0 时返回 0，避免除零。
fn average_ms(total: Duration, count: u64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    total.as_secs_f64() * 1000.0 / count as f64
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
    /// 尚未抓到首帧时连续收到 NoChange 的起点；抓到首帧或降级后清空。
    dxgi_no_frame_since: Option<Instant>,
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
            dxgi_no_frame_since: None,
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
                        self.dxgi_no_frame_since = None;
                        // 真正抓到画面才算恢复，重绑成功本身不能清零退避。
                        self.rebuild_backoff.record_success();
                        frame
                    }
                    CaptureOutcome::NoChange => {
                        self.no_change_calls = self.no_change_calls.saturating_add(1);
                        // 能正常返回「无变化」说明复制会话是活的，同样算恢复。
                        self.rebuild_backoff.record_success();
                        // 运行期零帧看门狗：尚未出首帧却持续无变化时自动降级到 WGC/GDI。
                        if self.captured_frames == 0 {
                            let now = Instant::now();
                            let since = *self.dxgi_no_frame_since.get_or_insert(now);
                            if dxgi_no_frame_fallback_due(
                                self.captured_frames,
                                Some(since),
                                now,
                                self.last_dxgi_fallback_at,
                            ) {
                                self.last_dxgi_fallback_at = Some(now);
                                self.dxgi_no_frame_since = Some(now);
                                match self.rebuild_pipeline_avoiding_dxgi() {
                                    Ok(()) => {
                                        info!(
                                            capture = self.capture.kind(),
                                            "DXGI 连续无新帧且未出首帧，已自动降级到备用采集后端"
                                        );
                                        return Ok(());
                                    }
                                    Err(error) => {
                                        warn!(
                                            %error,
                                            "DXGI 无新帧自动降级失败，继续使用 DXGI 重试"
                                        );
                                    }
                                }
                            }
                        }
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
