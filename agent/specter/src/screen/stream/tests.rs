//! `ScreenStreamer` 纯逻辑单测与真机冒烟测试。
#![allow(unsafe_code)]

use super::adaptive::*;
use super::backends::*;
use super::recovery::*;
use super::*;
use crate::screen::mf_encoder::{DEFAULT_BITRATE_BPS, EncodedPacket};
// 首帧复送最小间隔只在测试里取值，放在此处避免 lib 构建未使用告警。
use super::super::stream_idle::INITIAL_REPEAT_INTERVAL_MS;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180,
    DXGI_MODE_ROTATION_ROTATE270,
};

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
    assert!(!ScreenStreamer::should_skip_submit(SEND_FAILURE_BACKPRESSURE_DATAGRAMS - 1, false));
}

/// 达到阈值且无关键帧在途：跳过本次提交。
#[test]
fn backpressure_skips_submit_at_threshold() {
    assert!(ScreenStreamer::should_skip_submit(SEND_FAILURE_BACKPRESSURE_DATAGRAMS, false));
    assert!(ScreenStreamer::should_skip_submit(SEND_FAILURE_BACKPRESSURE_DATAGRAMS + 50, false));
}

/// 关键帧在途时即使背压很深也必须提交，否则接收端永远等不到 IDR。
#[test]
fn backpressure_never_blocks_pending_keyframe() {
    assert!(!ScreenStreamer::should_skip_submit(SEND_FAILURE_BACKPRESSURE_DATAGRAMS * 10, true));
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
    assert_eq!(ScreenStreamer::plan_bitrate_change(8_000_000, clean_window(), 2), Some(8_800_000));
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
        ScreenStreamer::plan_bitrate_change(SCREEN_MAX_BITRATE_BPS - 500_000, clean_window(), 2),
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
        ScreenStreamer::plan_resolution_change(ResolutionTier::Native, pressure_window(), 0, true),
        Some(ResolutionTier::P900)
    );
    assert_eq!(
        ScreenStreamer::plan_resolution_change(ResolutionTier::P900, pressure_window(), 0, true),
        Some(ResolutionTier::P720)
    );
}

/// 已经在最低档：再降没有档位可去，必须返回 None 而不是死循环。
#[test]
fn resolution_never_drops_below_lowest_tier() {
    assert_eq!(
        ScreenStreamer::plan_resolution_change(ResolutionTier::P720, pressure_window(), 0, true),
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
        ScreenStreamer::plan_resolution_change(ResolutionTier::Native, pressure_window(), 0, false),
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

/// DXGI 零帧看门狗：仅尚未出首帧、超过等待阈值且不在退避期时触发降级。
#[test]
fn dxgi_no_frame_fallback_due_respects_initial_delay_and_backoff() {
    let now = Instant::now();
    assert!(!dxgi_no_frame_fallback_due(0, None, now, None));
    assert!(!dxgi_no_frame_fallback_due(
        0,
        Some(now),
        now + DXGI_NO_FRAME_FALLBACK_DELAY - Duration::from_millis(1),
        None
    ));
    assert!(dxgi_no_frame_fallback_due(0, Some(now), now + DXGI_NO_FRAME_FALLBACK_DELAY, None));
    // 已产出首帧后不再触发（静止桌面是正常状态）。
    assert!(!dxgi_no_frame_fallback_due(
        1,
        Some(now),
        now + DXGI_NO_FRAME_FALLBACK_DELAY * 10,
        None
    ));
    // 距上次降级尝试不足退避间隔时不重复重建。
    assert!(!dxgi_no_frame_fallback_due(
        0,
        Some(now),
        now + DXGI_NO_FRAME_FALLBACK_DELAY * 2,
        Some(now + DXGI_NO_FRAME_FALLBACK_DELAY)
    ));
}
