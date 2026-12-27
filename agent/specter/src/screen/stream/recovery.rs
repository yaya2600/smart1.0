//! 屏幕流恢复与重建路径：零拷贝退避重试、NV12 池缩容、DXGI/GPU 设备丢失与编码器重建。

use std::time::{Duration, Instant};

use red_cell_common::demon::ScreenFrameQueue;
use tracing::{debug, info, warn};

use super::super::encoder::ScreenEncoder;
use super::super::mf_encoder::{DEFAULT_BITRATE_BPS, MfEncoderConfig};
use super::super::nv12_converter::{INITIAL_OUTPUT_SLOT_COUNT, Nv12Converter};
use super::super::nv12_cpu_converter::{Nv12CpuConverter, nv12_buffer_len};
use super::adaptive::{
    ResolutionTier, apply_max_height_cap, recommended_bitrate_bps, scale_dimensions,
};
use super::backends::{
    CaptureBackend, FrameConverter, GdiBackend, WgcBackend, build_components,
    create_capture_backend, create_gdi_backend, create_wgc_backend, rotation_swaps_dimensions,
};
use super::{ScreenStreamError, ScreenStreamer, reset_static_refresh_for_encoder};

/// 硬件编码器「已送帧但长时间没有任何码流」的判定阈值。
///
/// 正常硬件编码器在收到首帧后的百毫秒级就会吐出码流。本机 AMDh264Encoder
/// 实测会停在「送 1 帧后不再发 NeedInput」的状态；超过这个时限还没有输出，
/// 说明当前驱动与这套调用方式不兼容，必须整条管道重建并降级。
pub(super) const HARDWARE_STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// GPU 设备丢失/暂停后整条管道重建的最小重试间隔。
///
/// 驱动重置瞬间新设备创建也可能失败；1 秒节流避免每拍都重建 D3D11/MF，
/// 又能比零拷贝 60 秒自动重试更快把画面拉回来。
const DEVICE_LOST_REBUILD_INTERVAL: Duration = Duration::from_secs(1);

/// 零拷贝硬件直通脏包降级阈值。
///
/// 首帧阶段（尚无有效码流）累计 5 个垃圾输出，或运行中途连续 5 个垃圾输出
/// 即可判定零拷贝不兼容，无需傻等 5 秒超时，立即退回 NV12 回读硬件编码。
pub(super) const ZERO_COPY_GARBAGE_FALLBACK_THRESHOLD: u64 = 5;

/// 零拷贝槽位被判定为「编码器仍持有」的最长等待时间。
///
/// 异步 MFT 正常在几十毫秒内就会完成上一帧并吐出输出事件；若某个槽位的提交
/// 序号超过该时限仍未被 `completed_frames()` 追上，说明驱动可能吞掉了输出/空
/// 输出事件。继续等待会在槽位耗尽后永久丢帧，因此超时后直接降级到 NV12 回读
/// 硬件编码，避免已出过帧后看门狗不再触发的静默卡死。
pub(super) const ZERO_COPY_SLOT_STALL_TIMEOUT: Duration = Duration::from_secs(2);

/// 零拷贝自动降级后首次重试恢复的间隔。
pub(super) const ZERO_COPY_RETRY_BASE_INTERVAL: Duration = Duration::from_secs(60);

/// 零拷贝连续重试失败时退避时长的上限。
pub(super) const ZERO_COPY_RETRY_MAX_INTERVAL: Duration = Duration::from_secs(600);

/// 重试退避最多翻倍的次数（60s × 2^4 = 960s，再被上限钳到 600s）。
const ZERO_COPY_RETRY_BACKOFF_SHIFT_MAX: u32 = 4;

/// 零拷贝重试成功后保持健康多久才清零退避计数。
pub(super) const ZERO_COPY_STABLE_RESET_INTERVAL: Duration = Duration::from_secs(300);

/// NV12 输出池扩容后保持空闲多久才尝试回收多余纹理。
pub(super) const NV12_POOL_IDLE_SHRINK_INTERVAL: Duration = Duration::from_secs(30);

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
pub(super) const DXGI_FALLBACK_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// 会话恢复后重建采集管线的失败重试间隔，单位秒。
///
/// 三个采集后端同时初始化失败属于致命状态；限制重试频率，避免每拍都
/// 创建 D3D11 设备和编码器，把显存与句柄耗光。
pub(super) const RESUME_REBUILD_RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// 判断零拷贝槽位等待是否已超过降级阈值。
///
/// 抽成纯函数便于单测覆盖起点为空、刚等待、刚好到期和超时几种情况。
pub(super) fn slot_wait_timed_out(
    busy_since: Option<Instant>,
    now: Instant,
    timeout: Duration,
) -> bool {
    busy_since.is_some_and(|since| now.saturating_duration_since(since) >= timeout)
}

/// 判断零拷贝硬件输出是否已进入需要降级的脏包状态。
///
/// 首帧阶段看累计垃圾数；运行中途只看连续垃圾数，避免偶发单个坏样本误触发。
pub(super) fn zero_copy_garbage_should_fallback(
    emitted_packets: u64,
    garbage_outputs: u64,
    consecutive_garbage_outputs: u64,
) -> bool {
    (emitted_packets == 0 && garbage_outputs >= ZERO_COPY_GARBAGE_FALLBACK_THRESHOLD)
        || consecutive_garbage_outputs >= ZERO_COPY_GARBAGE_FALLBACK_THRESHOLD
}

/// 按连续失败次数计算零拷贝重试退避：60s、120s、240s...，封顶 600s。
pub(super) fn zero_copy_retry_delay(attempts: u32) -> Duration {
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
pub(super) fn nv12_pool_idle_shrink_interval() -> Duration {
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
pub(super) fn nv12_pool_shrink_target(current: usize, initial: usize, last_slot: usize) -> usize {
    initial.max(last_slot.saturating_add(1)).min(current)
}

impl ScreenStreamer {
    /// 记录一次零拷贝自动降级，并按指数退避安排下一次恢复尝试。
    pub(super) fn schedule_zero_copy_retry(&mut self) {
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
    pub(super) fn clear_zero_copy_retry(&mut self) {
        self.zero_copy_retry_at = None;
        self.zero_copy_retry_attempts = 0;
        self.zero_copy_recovered_at = None;
    }

    /// 到点后自动尝试从 CPU 回读恢复为零拷贝硬件直通。
    pub(super) fn maybe_retry_zero_copy(&mut self) -> Result<(), ScreenStreamError> {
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
    pub(super) fn reset_zero_copy_retry_backoff_if_stable(&mut self) {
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
    pub(super) fn maybe_shrink_nv12_pool(&mut self) {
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
    pub(super) fn handle_device_lost(&mut self) -> Result<(), ScreenStreamError> {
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
    pub(super) fn handle_access_lost(&mut self) -> Result<(), ScreenStreamError> {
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
        let tier = self.current_resolution_tier;
        // DXGI 走当前分辨率档位重建，保留自适应选择，避免保温恢复后突然跳回原生分辨率；
        // WGC/GDI 本就是原尺寸 CPU 路径，沿用整链组件重建。
        let rebuild_result = if matches!(self.capture, CaptureBackend::Dxgi(_)) {
            self.rebuild_converter_at_resolution(tier)
        } else {
            self.rebuild_pipeline_components(force_software)
        };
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
    pub(super) fn reset_after_session_resume(&mut self) {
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
    pub(super) fn rebuild_encoder_at_bitrate(
        &mut self,
        bitrate_bps: u32,
    ) -> Result<(), ScreenStreamError> {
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

    /// 按目标档位重建转换器与编码器（只对 DXGI 生效）。
    ///
    /// 采集器与桌面纹理不动，缩放由 NV12 转换器里的视频处理器在 GPU 内
    /// 重采样完成，因此不需要重绑 `IDXGIOutputDuplication`。WGC/GDI 是
    /// CPU 路径，这类虚拟机上链路瓶颈通常不是带宽，缩分辨率只会多占
    /// 一次 CPU 重采样，保持原尺寸即可。
    pub(super) fn rebuild_converter_at_resolution(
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

    /// 只用当前 D3D11 设备重建转换器与编码器。
    ///
    /// 采集器由调用方保证已经绑定到当前桌面尺寸；本函数不碰
    /// `IDXGIOutputDuplication`，因此不会额外创建 GPU 设备。
    pub(super) fn rebuild_pipeline_components(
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
    pub(super) fn rebuild_pipeline(
        &mut self,
        force_software: bool,
    ) -> Result<(), ScreenStreamError> {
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
    pub(super) fn rebuild_pipeline_avoiding_dxgi(&mut self) -> Result<(), ScreenStreamError> {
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
    pub(super) fn rebuild_wgc_components(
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
    pub(super) fn rebuild_gdi_components(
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
}
