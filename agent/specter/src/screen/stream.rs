//! 屏幕流编码管道：采集 → NV12 转换 → H.264 编码 → 帧队列（S11）。
//!
//! 本模块只负责「把桌面变成可发送的 `ScreenFrame`」，不碰网络：
//! 主循环每 33 ms 调一次 [`ScreenStreamer::pump`]，拿到帧后用自己的
//! 传输通道（legacy 回调或 ECDH 会话包）发出去。
//!
//! 设计取舍：
//! - **不 spawn 线程**：specter 跑在 `current_thread` 运行时上，DXGI/MF 对象
//!   也不保证可以跨线程移动，推流必须在主循环里有限步进；
//! - **非阻塞抓帧**：`AcquireNextFrame(0)` 只取当前已就绪的帧，没有新画面就
//!   立刻返回，绝不为了等一帧把主循环卡住；
//! - **宁可丢帧不攒延迟**：复用 common 的容量 2 队列，满了丢最旧；
//! - **丢帧补关键帧**：丢帧后由 `ScreenKeyframeThrottle` 节流到 250 ms 一次，
//!   另外每 5 秒兜底一个 IDR，避免接收端长期花屏。

use std::time::{Duration, Instant};

use red_cell_common::demon::{
    ScreenFrame, ScreenFrameFlags, ScreenFrameQueue, ScreenKeyframeCause, ScreenKeyframeThrottle,
};
use tracing::{debug, info, warn};

use super::dxgi_capture::{CaptureOutcome, DxgiCapture, DxgiCaptureError};
use super::encoder::ScreenEncoder;
use super::mf_encoder::{
    DEFAULT_BITRATE_BPS, DEFAULT_FPS, EncodedPacket, MfEncoderConfig, MfEncoderError,
};
use super::nv12_converter::{Nv12Converter, Nv12ConverterError};
use super::stream_idle::IdleResubmitPacer;
use super::stream_rebuild::RebuildBackoff;

/// 统计日志间隔，单位秒。
///
/// 30 fps 下逐帧打日志会写满磁盘；5 秒一次足够看清 fps、丢帧和编码器状态。
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// 抓帧等待时长，单位毫秒。
///
/// 0 = 只取已经就绪的帧。推流节拍由主循环的 33 ms sleep 控制，
/// 这里再等就会把「采集」和「发送」串成一条更长的阻塞链。
const NON_BLOCKING_ACQUIRE_MS: u32 = 0;

/// 硬件编码器「已送帧但长时间没有任何码流」的判定阈值。
///
/// 正常硬件编码器在收到首帧后的百毫秒级就会吐出码流。本机 AMDh264Encoder
/// 实测会停在「送 1 帧后不再发 NeedInput」的状态；超过这个时限还没有输出，
/// 说明当前驱动与这套调用方式不兼容，必须整条管道重建并强制软件编码。
const HARDWARE_STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// 把一帧已编码码流包装成线上帧。
///
/// 阶段 1a 不拆分片：`fragment_index = 0`、`fragment_total = 1`。
/// 抽成自由函数是为了让字段映射可以脱离 DXGI 做单元测试。
fn packet_to_screen_frame(
    frame_seq: u32,
    capture_ts_us: u64,
    packet: &EncodedPacket,
) -> ScreenFrame {
    let flags =
        if packet.keyframe { ScreenFrameFlags::keyframe() } else { ScreenFrameFlags::default() };
    ScreenFrame {
        frame_seq,
        capture_ts_us,
        flags,
        fragment_index: 0,
        fragment_total: 1,
        payload: packet.data.clone(),
    }
}

/// 屏幕流编码管道。
pub struct ScreenStreamer {
    /// DXGI 桌面采集器（只采主屏）。
    capture: DxgiCapture,
    /// GPU 内 BGRA → NV12 转换器。
    converter: Nv12Converter,
    /// H.264 编码器（硬件优先，软件兜底）。
    encoder: ScreenEncoder,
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
    /// 累计调用 pump 的次数；用于判断主循环是否真的在按 33 ms 推进。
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
    /// 静帧重复提交节拍器（500 ms 一次）。
    idle_pacer: IdleResubmitPacer,
    /// 最后一次拿到编码输出的时刻；硬件卡死看门狗据此判断。
    last_output_at: Instant,
    /// 桌面静止期间复用上一帧的次数。
    idle_reused: u64,
    /// 桌面复制失效后的重试节拍；避免每拍重建整条管道。
    rebuild_backoff: RebuildBackoff,
}

impl ScreenStreamer {
    /// 创建完整管道：采集器 → 转换器 → 编码器。
    ///
    /// 首帧立即请求 IDR，避免打开页面后先收到一串无法解码的 P 帧。
    pub fn new() -> Result<Self, ScreenStreamError> {
        let capture = DxgiCapture::new()?;
        let converter = Nv12Converter::new(
            capture.device(),
            capture.context(),
            capture.width(),
            capture.height(),
            capture.rotation(),
        )?;
        let config = MfEncoderConfig::new(
            converter.width(),
            converter.height(),
            DEFAULT_FPS,
            DEFAULT_BITRATE_BPS,
        );
        let mut encoder = ScreenEncoder::new(capture.device(), capture.context(), config)?;
        encoder.request_keyframe();

        info!(
            width = converter.width(),
            height = converter.height(),
            hardware = encoder.is_hardware(),
            encoder = encoder.encoder_name(),
            "屏幕流管道已创建"
        );

        let now = Instant::now();
        Ok(Self {
            capture,
            converter,
            encoder,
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
            idle_pacer: IdleResubmitPacer::with_default_interval(),
            last_output_at: now,
            idle_reused: 0,
            rebuild_backoff: RebuildBackoff::with_defaults(),
        })
    }

    /// 推进一次采集/编码，返回本次可以发送的帧（按序号从旧到新）。
    ///
    /// 调用方拿到空列表是正常情况：桌面静止、编码器还没吐出码流、
    /// 或正处在背压状态。
    pub fn pump(&mut self) -> Result<Vec<ScreenFrame>, ScreenStreamError> {
        let now_us = self.started.elapsed().as_micros() as u64;

        // 周期兜底：接收端可能因为丢包长期缺少参考帧，每 5 秒补一个 IDR。
        if self.throttle.request(now_us, ScreenKeyframeCause::PeriodicFallback) {
            self.encoder.request_keyframe();
            // 请求已经交给编码器，清掉「在途」标志，5 秒后才能再次兜底。
            self.throttle.take();
        }

        // 编码器忙时不要抓新帧：抓了也必须丢掉，只会白占一次 GPU 复制。
        self.pump_calls = self.pump_calls.saturating_add(1);

        // 硬件卡死看门狗：已经送过帧却始终没有码流，说明当前驱动与这套
        // 异步调用方式不兼容。重建管道并强制软件编码，保证产品能出图；
        // 硬件兼容性问题单独立项排查，不阻塞上线。
        if self.encoder.is_hardware()
            && self.submitted_frames > 0
            && self.emitted_packets == 0
            && self.last_output_at.elapsed() >= HARDWARE_STALL_TIMEOUT
        {
            warn!(
                encoder = self.encoder.encoder_name(),
                submitted = self.submitted_frames,
                timeout_secs = HARDWARE_STALL_TIMEOUT.as_secs(),
                "硬件编码器长时间无输出，切换到软件编码"
            );
            self.rebuild_pipeline(true)?;
        }

        if self.encoder.needs_input() {
            self.input_ready_calls = self.input_ready_calls.saturating_add(1);
            self.submit_one_frame()?;
        }

        let packets = self.encoder.poll(Duration::ZERO)?;
        // 有输出就刷新看门狗基准；硬件真正工作时不会误判。
        if !packets.is_empty() {
            self.last_output_at = Instant::now();
        }
        for packet in packets {
            let frame = packet_to_screen_frame(self.frame_seq, now_us, &packet);
            self.frame_seq = self.frame_seq.wrapping_add(1);
            self.emitted_packets = self.emitted_packets.saturating_add(1);

            let outcome = self.queue.push(frame);
            if outcome.dropped_frame() {
                // 队列溢出说明发送端跟不上；参考链已断，必须补 IDR。
                if self.throttle.request(now_us, ScreenKeyframeCause::FrameLoss) {
                    self.encoder.request_keyframe();
                    self.throttle.take();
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

    /// 抓一帧并提交给编码器；无论成功失败都保证释放 DXGI 帧。
    fn submit_one_frame(&mut self) -> Result<(), ScreenStreamError> {
        let outcome = self.capture.acquire_with_timeout(NON_BLOCKING_ACQUIRE_MS)?;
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

        let timestamp_100ns = self.elapsed_100ns();
        let converted =
            self.converter.convert(captured.texture()).map_err(ScreenStreamError::Convert);

        // DXGI 规定拿到帧后必须 ReleaseFrame，否则下一次抓帧会一直失败。
        if let Err(error) = self.capture.release() {
            return Err(ScreenStreamError::Capture(error));
        }

        let slot = converted?;
        // 有新画面就重置节拍：下一次静止可以立刻复送这张纹理。
        self.idle_pacer.reset();
        self.last_slot = Some(slot);
        self.submit_slot(slot, timestamp_100ns)
    }

    /// 桌面静止时按低频率复送上一张 NV12 纹理（约 2 fps）。
    ///
    /// 还没抓到过任何帧时直接跳过：没有纹理可送，等下一次真实抓帧。
    fn submit_idle_frame(&mut self) -> Result<(), ScreenStreamError> {
        let Some(slot) = self.last_slot else {
            return Ok(());
        };
        if !self.idle_pacer.should_submit(Instant::now()) {
            return Ok(());
        }
        let timestamp_100ns = self.elapsed_100ns();
        self.idle_reused = self.idle_reused.saturating_add(1);
        self.submit_slot(slot, timestamp_100ns)
    }

    /// 把指定槽位的 NV12 纹理提交给编码器，并更新提交/背压计数。
    fn submit_slot(&mut self, slot: usize, timestamp_100ns: i64) -> Result<(), ScreenStreamError> {
        let texture = self
            .converter
            .texture(slot)
            .ok_or(ScreenStreamError::MissingConvertedTexture { slot })?;
        let accepted =
            self.encoder.try_submit(texture, timestamp_100ns).map_err(ScreenStreamError::Submit)?;
        if accepted {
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
        match self.capture.rebind() {
            Err(error) => {
                warn!(
                    error = %error,
                    retry_in_ms = retry_delay.as_millis() as u64,
                    consecutive_failures = failures,
                    "桌面复制会话重绑失败，等待下一次重试"
                );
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

    /// 会话恢复后清掉旧参考链的状态；保留帧序号与累计统计。
    fn reset_after_session_resume(&mut self) {
        // 失效前编码好的帧继续补发没有意义，清空后由关键帧重建参考链。
        self.queue = ScreenFrameQueue::new();
        self.throttle.take();
        self.last_slot = None;
        self.idle_pacer.reset();
        self.last_output_at = Instant::now();
    }

    /// 只用当前 D3D11 设备重建转换器与编码器。
    ///
    /// 采集器由调用方保证已经绑定到当前桌面尺寸；本函数不碰
    /// `IDXGIOutputDuplication`，因此不会额外创建 GPU 设备。
    fn rebuild_pipeline_components(
        &mut self,
        force_software: bool,
    ) -> Result<(), ScreenStreamError> {
        let converter = Nv12Converter::new(
            self.capture.device(),
            self.capture.context(),
            self.capture.width(),
            self.capture.height(),
            self.capture.rotation(),
        )?;
        let config = MfEncoderConfig::new(
            converter.width(),
            converter.height(),
            DEFAULT_FPS,
            DEFAULT_BITRATE_BPS,
        );
        // force_software=true 用于硬件卡死看门狗：跳过硬件枚举，直接建软件编码器。
        let mut encoder = if force_software {
            ScreenEncoder::new_software(self.capture.device(), self.capture.context(), config)?
        } else {
            ScreenEncoder::new(self.capture.device(), self.capture.context(), config)?
        };
        encoder.request_keyframe();

        self.converter = converter;
        self.encoder = encoder;
        self.reset_after_session_resume();

        info!(
            width = self.converter.width(),
            height = self.converter.height(),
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
        // 「采集器新、转换器旧」的半成品状态。
        let capture = DxgiCapture::new()?;
        let converter = Nv12Converter::new(
            capture.device(),
            capture.context(),
            capture.width(),
            capture.height(),
            capture.rotation(),
        )?;
        let config = MfEncoderConfig::new(
            converter.width(),
            converter.height(),
            DEFAULT_FPS,
            DEFAULT_BITRATE_BPS,
        );
        // force_software=true 用于硬件卡死看门狗：跳过硬件枚举，直接建软件编码器。
        let mut encoder = if force_software {
            ScreenEncoder::new_software(capture.device(), capture.context(), config)?
        } else {
            ScreenEncoder::new(capture.device(), capture.context(), config)?
        };
        encoder.request_keyframe();

        self.capture = capture;
        self.converter = converter;
        self.encoder = encoder;
        // 旧队列里的帧属于旧尺寸/旧参考链，继续发会让接收端花屏。
        self.reset_after_session_resume();

        info!(
            width = self.converter.width(),
            height = self.converter.height(),
            hardware = self.encoder.is_hardware(),
            "屏幕流管道已重建"
        );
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
        // 编码器跳过重复画面时会回一个空样本（AMD VCE 实测）。
        // 被跳过的输入已经处理完毕，不属于「在途」，必须从积压里扣掉；
        // 否则静态桌面下这个数会以约 2 帧/秒线性上涨，看起来像内存泄漏。
        let skipped = self.encoder.empty_outputs();
        // 真正的在途量：已提交 - 已出码流 - 已确认跳过。
        let in_flight =
            self.submitted_frames.saturating_sub(self.emitted_packets).saturating_sub(skipped);
        info!(
            hardware = self.encoder.is_hardware(),
            encoder = self.encoder.encoder_name(),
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
            in_flight = in_flight,
            skipped_frames = skipped,
            encode_fps = window_packets as f64 / window,
            "屏幕流编码统计"
        );
        self.last_emitted_packets = self.emitted_packets;
        self.last_stats = Instant::now();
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
            .finish()
    }
}

/// 屏幕流管道错误。
#[derive(Debug, thiserror::Error)]
pub enum ScreenStreamError {
    /// 采集器初始化或抓帧失败。
    #[error("桌面采集失败：{0}")]
    Capture(#[from] DxgiCaptureError),

    /// 转换器初始化失败。
    #[error("创建 NV12 转换器失败：{0}")]
    ConverterCreate(#[from] Nv12ConverterError),

    /// 编码器初始化失败。
    #[error("创建 H.264 编码器失败：{0}")]
    EncoderCreate(#[from] MfEncoderError),

    /// 单帧颜色转换失败。
    #[error("BGRA 转 NV12 失败：{0}")]
    Convert(#[source] Nv12ConverterError),

    /// 编码器拒绝接收输入（非背压类错误）。
    #[error("提交编码帧失败：{0}")]
    Submit(#[source] MfEncoderError),

    /// 编码器取码流失败。
    #[error("读取编码输出失败：{0}")]
    Poll(#[source] MfEncoderError),

    /// 转换器返回了槽位下标，但对应纹理不存在（内部状态不一致）。
    #[error("转换器没有返回槽位 {slot} 的输出纹理")]
    MissingConvertedTexture {
        /// 转换器返回的槽位下标。
        slot: usize,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一段假码流，只验证字段映射，不碰 DXGI。
    fn sample_packet(keyframe: bool) -> EncodedPacket {
        EncodedPacket {
            data: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0xAA],
            timestamp_100ns: 123,
            duration_100ns: 333_333,
            keyframe,
        }
    }

    #[test]
    fn packet_to_screen_frame_maps_keyframe_flag() {
        let frame = packet_to_screen_frame(7, 42, &sample_packet(true));
        assert_eq!(frame.frame_seq, 7);
        assert_eq!(frame.capture_ts_us, 42);
        assert!(frame.flags.is_keyframe());
        assert_eq!(frame.fragment_index, 0);
        assert_eq!(frame.fragment_total, 1);
        assert_eq!(frame.payload, sample_packet(true).data);
    }

    #[test]
    fn packet_to_screen_frame_maps_non_keyframe_flag() {
        let frame = packet_to_screen_frame(8, 43, &sample_packet(false));
        assert!(!frame.flags.is_keyframe());
    }
}
