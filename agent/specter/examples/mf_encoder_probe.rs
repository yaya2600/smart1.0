//! 手工验证 S6/S7：DXGI 采集 → GPU 转 NV12 → MF H.264 编码。
//!
//! 运行（默认硬件优先、失败自动降级）：
//! `cargo run -p specter --example mf_encoder_probe --target x86_64-pc-windows-msvc`
//!
//! 强制软件兜底（验证 S7）：
//! `cargo run -p specter --example mf_encoder_probe --target x86_64-pc-windows-msvc -- --software`
//!
//! 合成变化画面（测硬件编码器真实吞吐，不依赖桌面是否有变化）：
//! `... -- --synthetic`
//! 可选 `--width 1920 --height 1080` 改合成输入分辨率，`--seconds 10` 拉长采样，
//! `--bitrate 8000000` 改目标码率（单位 bit/s，默认 8 Mbps）。
//! 全部参数见 `--help`（该开关只打印用法，不会初始化抓屏）。
//!
//! 判定标准：
//! - 能枚举并配置成功一个硬件编码器；
//! - `--synthetic` 下持续产出码流；帧率上限由分辨率与编码器质量档决定：
//!   本机 RX580（AMDh264Encoder，QualityVsSpeed=0/10）实测 3440x1440 约 25.7 fps、
//!   1920x1080 约 56.3 fps、640x360 约 249 fps；QualityVsSpeed=100 时约减半；
//! - 第一段码流以 Annex-B 起始码开头，并且包含 SPS + PPS + IDR；
//! - 码流整体落盘，可用外部播放器（或 master 侧解码器）复核。
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use specter::screen::{
    CaptureOutcome, DEFAULT_BITRATE_BPS, DEFAULT_FPS, DxgiCapture, EncodedPacket, MfEncoderConfig,
    Nv12Converter, ScreenEncoder,
};

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext};
use windows::Win32::Media::MediaFoundation::{IMFMediaBuffer, MFCreateMemoryBuffer};

/// 默认采样时长，单位秒。
const SAMPLE_SECONDS: u64 = 5;

/// 硬件路径的码流落盘路径，便于用播放器复核。
const HARDWARE_OUTPUT_PATH: &str = r"D:\claude\_mf_encoder_probe.h264";

/// 软件兜底路径的码流落盘路径，与硬件分开，方便对比画质与体积。
const SOFTWARE_OUTPUT_PATH: &str = r"D:\claude\_mf_software_probe.h264";

/// Media Foundation 时间单位：1 秒 = 10,000,000 个 100 纳秒。
const TIME_UNITS_PER_SECOND: i64 = 10_000_000;

/// H.264 NAL 类型掩码。
const NAL_TYPE_MASK: u8 = 0x1F;

/// 排空阶段的单轮轮询时长：一次 poll 内部会以 1ms 间隔收事件，
/// 100ms 足以把驱动已经准备好的输出全部取回来。
const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 连续多少轮「没有新码流」才认为队列已排空；留两轮是为了跨过驱动的
/// 事件投递抖动，避免把最后一帧漏在队列里。
const DRAIN_IDLE_ROUNDS: u32 = 2;

/// 排空阶段的总时长上限，防止驱动异常时探针永久挂住。
const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// 每秒打印一次进度，便于观察编码器是否进入稳态。
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

/// 合成画面的平铺格子边长（像素）。源图按此周期平铺后整体滚动，
/// 保证每一帧都带来真实的整幅位移，而不是只改几行亮度。
const SYNTHETIC_TILE: usize = 128;

/// 每帧水平滚动步长（像素）。取质数 3，避免与格子边界同相导致若干帧
/// 看起来完全一样。
const SYNTHETIC_STEP_X: usize = 3;

/// 每帧垂直滚动步长（像素）。与水平步长互质，斜向运动不会周期性重合。
const SYNTHETIC_STEP_Y: usize = 5;

/// 合成噪声的固定种子。固定值是为了让每次探针跑出同一幅画面，
/// 便于跨版本对比帧率。
const SYNTHETIC_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// 合成路径的 MF 内存缓冲池大小：4 个缓冲轮转，保证编码器仍持有上一帧
/// 样本时不会覆写同一块内存。
const SYNTHETIC_BUFFER_POOL: usize = 4;

/// 码流累计器：把每轮 poll 出来的段汇总，结尾统一打印。
#[derive(Default)]
struct PacketStats {
    /// 非空码流段数。
    segments: u64,
    /// 关键帧段数。
    keyframes: u64,
    /// 累计码流字节数。
    bytes: u64,
    /// 拼好的完整码流。
    stream: Vec<u8>,
    /// 第一段码流，用于检查 Annex-B / SPS / PPS / IDR。
    first: Option<Vec<u8>>,
}

impl PacketStats {
    /// 吃进一轮 poll 的结果。
    fn absorb(&mut self, packets: Vec<EncodedPacket>) {
        for packet in packets {
            self.segments += 1;
            self.bytes += packet.data.len() as u64;
            if packet.keyframe {
                self.keyframes += 1;
            }
            if self.first.is_none() {
                self.first = Some(packet.data.clone());
            }
            self.stream.extend_from_slice(&packet.data);
        }
    }
}

/// 打印命令行用法；`--help` 在初始化抓屏之前调用。
fn print_usage() {
    println!(
        "mf_encoder_probe：验证 DXGI 采集 -> NV12 转换 -> Media Foundation H.264 编码。\n\
         \n\
         用法：\n\
         \x20 mf_encoder_probe [选项]\n\
         \n\
         选项：\n\
         \x20 --software          强制软件编码兜底（默认硬件优先，失败自动降级）\n\
         \x20 --synthetic         使用合成画面，不读桌面；默认尺寸取当前桌面\n\
         \x20 --noise             合成画面改为满幅随机噪声（配合 --synthetic）\n\
         \x20 --seconds N         采样时长，单位秒（默认 5）\n\
         \x20 --width N           合成画面宽度，必须是偶数（默认当前桌面宽度）\n\
         \x20 --height N          合成画面高度，必须是偶数（默认当前桌面高度）\n\
         \x20 --bitrate N         目标码率，单位 bit/s（默认 8000000）\n\
         \x20 --help, -h          打印本说明后退出，不初始化抓屏\n\
         \n\
         判定标准见文件顶部注释与 docs/SCREEN-STREAM-PROTOCOL.md。"
    );
}

/// 主函数。
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 诊断期间打开 tracing：编码器事件与降级原因只写日志，不干扰控制台统计。
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();

    let args: Vec<String> = std::env::args().collect();
    // 先处理 --help：必须在 DxgiCapture::new() 之前返回，否则在无桌面/
    // 远程会话里会直接初始化抓屏并可能报错，用户拿不到用法说明。
    if args.iter().any(|argument| argument == "--help" || argument == "-h") {
        print_usage();
        return Ok(());
    }
    let force_software = args.iter().any(|argument| argument == "--software");
    let synthetic = args.iter().any(|argument| argument == "--synthetic");
    // 默认用滚动桌面图案；`--noise` 换成满幅随机噪声，用来测最坏情况。
    let motion = if args.iter().any(|argument| argument == "--noise") {
        SyntheticMotion::Noise
    } else {
        SyntheticMotion::Desktop
    };
    let sample_seconds = option_value(&args, "--seconds")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(SAMPLE_SECONDS)
        .max(1);
    let override_width = option_value(&args, "--width").and_then(|value| value.parse::<u32>().ok());
    let override_height =
        option_value(&args, "--height").and_then(|value| value.parse::<u32>().ok());
    // 码率只影响码控目标，不改变送帧节奏；调低用于验证驱动是否真的按目标压码率。
    let bitrate_bps = option_value(&args, "--bitrate")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(DEFAULT_BITRATE_BPS)
        .max(1);

    // 采集器同时提供 D3D11 设备与上下文；合成模式只需要设备，不碰复制接口。
    let mut capture = DxgiCapture::new()?;

    if synthetic {
        let (width, height) = match (override_width, override_height) {
            (Some(width), Some(height)) => (align_even(width), align_even(height)),
            _ => (align_even(capture.width()), align_even(capture.height())),
        };
        return run_synthetic(
            &capture,
            width,
            height,
            force_software,
            sample_seconds,
            motion,
            bitrate_bps,
        );
    }

    let mut converter = Nv12Converter::new(
        capture.device(),
        capture.context(),
        capture.width(),
        capture.height(),
        capture.rotation(),
    )?;
    println!(
        "采集/转换就绪：桌面 {}x{}，NV12 {}x{}，旋转 {:?}，槽位 {}",
        converter.input_width(),
        converter.input_height(),
        converter.width(),
        converter.height(),
        converter.rotation(),
        converter.slot_count()
    );

    let config =
        MfEncoderConfig::new(converter.width(), converter.height(), DEFAULT_FPS, bitrate_bps);
    // `--software` 强制软件路径，用于单独验证 S7；默认先试硬件、失败自动降级。
    let mut encoder = if force_software {
        ScreenEncoder::new_software(capture.device(), capture.context(), config)?
    } else {
        ScreenEncoder::new(capture.device(), capture.context(), config)?
    };
    print_encoder(&encoder);

    run_live(&mut capture, &mut converter, &mut encoder, config, force_software, sample_seconds)
}

/// 实时桌面采集路径：抓屏 → 转 NV12 → 送硬编，结束时排空队列。
fn run_live(
    capture: &mut DxgiCapture,
    converter: &mut Nv12Converter,
    encoder: &mut ScreenEncoder,
    config: MfEncoderConfig,
    force_software: bool,
    sample_seconds: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let frame_duration_100ns = TIME_UNITS_PER_SECOND / DEFAULT_FPS as i64;
    let start = Instant::now();

    let mut stats = PacketStats::default();
    let mut last_slot: Option<usize> = None;
    let mut captured_frames: u64 = 0;
    let mut submitted_frames: u64 = 0;
    let mut access_lost_count: u32 = 0;
    // 分段计时：定位「帧率上不去」是抓屏、转换、送帧还是收码流造成的。
    let mut capture_time = Duration::ZERO;
    let mut convert_time = Duration::ZERO;
    let mut submit_time = Duration::ZERO;
    let mut poll_time = Duration::ZERO;
    // 成功送帧的间隔统计：平均间隔约等于 1/编码帧率。
    let mut last_submit_at: Option<Instant> = None;
    let mut submit_gap_sum = Duration::ZERO;
    let mut submit_gap_max = Duration::ZERO;
    let mut last_progress = start;

    while start.elapsed() < Duration::from_secs(sample_seconds) {
        // 先收事件：NeedInput 决定何时能送帧，HaveOutput 给出码流。
        let poll_start = Instant::now();
        stats.absorb(encoder.poll(Duration::ZERO)?);
        poll_time += poll_start.elapsed();

        // 事件驱动送帧：编码器一喊「要输入」就立刻送。
        //
        // 不能像早先那样每轮无条件睡 33ms：硬件编码器的
        // METransformNeedInput 与编码完成之间没有缓冲，睡满一帧再送
        // 会把「编码延迟」串行叠加到每一帧上，实测被拖到约 10 fps。
        if !encoder.needs_input() {
            // 编码器暂时不收帧，让出 1ms，避免忙等占满 CPU。
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }

        // 不在应用层叠加 30fps 节流：AMDh264Encoder 不按输入类型里的
        // MF_MT_FRAME_RATE 自行节流（640x360 合成输入实测 249 fps，送帧
        // 间隔由编码器背压决定）。生产链路的 30fps 节拍由 screen_bridge 的
        // SPECTER_STREAM_TARGET_FPS（默认 30）+ 采集阻塞 + 补差控制；编码器
        // 吞吐不足时由该层丢帧，而不是
        // 在这里补睡。若将来遇到不自节流且背压不明显的驱动，再加「距上次
        // 送帧不足一拍就跳过」的最小间隔保护即可。

        // 已经有上一帧 NV12 时用 0 超时做非阻塞检查：
        // 桌面静止不能把 100ms 抓帧超时叠加到 30fps 的编码节奏里。
        let capture_start = Instant::now();
        let outcome = if last_slot.is_some() {
            capture.acquire_with_timeout(0)?
        } else {
            capture.acquire()?
        };
        capture_time += capture_start.elapsed();
        match outcome {
            CaptureOutcome::Frame(frame) => {
                // 新画面到达：在 GPU 内转成 NV12。
                let convert_start = Instant::now();
                let slot = converter.convert(frame.texture())?;
                convert_time += convert_start.elapsed();
                last_slot = Some(slot);
                capture.release()?;
                captured_frames += 1;
            }
            CaptureOutcome::NoChange => {
                // 桌面没变化：复用上一张 NV12 纹理，保持编码器流水线不断流。
            }
            CaptureOutcome::AccessLost => {
                // 分辨率/显示器变化会让复制接口失效，整条链路重建。
                access_lost_count += 1;
                *capture = DxgiCapture::new()?;
                *converter = Nv12Converter::new(
                    capture.device(),
                    capture.context(),
                    capture.width(),
                    capture.height(),
                    capture.rotation(),
                )?;
                *encoder = if force_software {
                    ScreenEncoder::new_software(capture.device(), capture.context(), config)?
                } else {
                    ScreenEncoder::new(capture.device(), capture.context(), config)?
                };
                last_slot = None;
            }
        }

        if let Some(slot) = last_slot {
            if let Some(texture) = converter.texture(slot) {
                let timestamp = submitted_frames as i64 * frame_duration_100ns;
                let submit_start = Instant::now();
                let accepted = encoder.try_submit(texture, 0, timestamp)?;
                submit_time += submit_start.elapsed();
                if accepted {
                    // 记录两次成功送帧之间的间隔，用来判断编码器吞吐。
                    if let Some(previous) = last_submit_at {
                        let gap = submit_start - previous;
                        submit_gap_sum += gap;
                        submit_gap_max = submit_gap_max.max(gap);
                    }
                    last_submit_at = Some(submit_start);
                    submitted_frames += 1;
                }
            }
        }

        if last_progress.elapsed() >= PROGRESS_INTERVAL {
            last_progress = Instant::now();
            println!(
                "[{:>3.1}s] 抓屏 {}，送编码 {}，出段 {}，空输出 {}，垃圾输出 {}",
                start.elapsed().as_secs_f64(),
                captured_frames,
                submitted_frames,
                stats.segments,
                encoder.empty_outputs(),
                encoder.garbage_outputs()
            );
        }
    }

    // 循环计时只算采样窗口，排空耗时单独统计，避免把两者混成一个帧率。
    let loop_elapsed = start.elapsed();
    let (drained, drain_elapsed) = drain_encoder(encoder, &mut stats)?;

    let elapsed = loop_elapsed.as_secs_f64();
    let total_elapsed = (loop_elapsed + drain_elapsed).as_secs_f64();
    let empty_outputs = encoder.empty_outputs();
    // 垃圾样本（无起始码/长度不足）单独计数：它既不是有效出帧，也不是编码器的正常跳过，
    // 混进空输出会把「编码器异常」误读成「画面无变化」。
    let garbage_outputs = encoder.garbage_outputs();
    let gap_count = submitted_frames.saturating_sub(1).max(1);

    println!(
        "统计：抓屏 {} 帧，送编码 {} 帧，输出 {} 段（关键帧 {}），空输出 {}，垃圾输出 {}，共 {} 字节，访问丢失 {} 次",
        captured_frames,
        submitted_frames,
        stats.segments,
        stats.keyframes,
        empty_outputs,
        garbage_outputs,
        stats.bytes,
        access_lost_count
    );
    println!(
        "有效码流帧率：{:.1} fps（{} 段 / {:.2} s）",
        stats.segments as f64 / elapsed,
        stats.segments,
        elapsed
    );
    println!(
        "送帧帧率：{:.1} fps（{} 帧 / {:.2} s）",
        submitted_frames as f64 / elapsed,
        submitted_frames,
        elapsed
    );
    println!(
        "排空：{} 段 / {:.1} ms（连续 {} 轮、每轮 {}ms 无输出即判定排空）",
        drained,
        drain_elapsed.as_secs_f64() * 1000.0,
        DRAIN_IDLE_ROUNDS,
        DRAIN_POLL_INTERVAL.as_millis()
    );
    println!(
        "排空后输出事件帧率：(段 {} + 空输出 {}) / {:.2} s = {:.1} fps（另计垃圾输出 {} 段，不算正常出帧）",
        stats.segments,
        empty_outputs,
        total_elapsed,
        (stats.segments + empty_outputs) as f64 / total_elapsed,
        garbage_outputs
    );
    println!(
        "内部计数：frames_submitted={} packets_emitted={}",
        encoder.frames_submitted(),
        encoder.packets_emitted()
    );
    println!(
        "送帧间隔：平均 {:.1} ms，最大 {:.1} ms",
        submit_gap_sum.as_secs_f64() * 1000.0 / gap_count as f64,
        submit_gap_max.as_secs_f64() * 1000.0
    );
    let readback = encoder.copy_back_elapsed();
    println!(
        "GPU 回读耗时（硬件与软件路径均需回读）：累计 {:.1} ms，平均 {:.2} ms/帧",
        readback.as_secs_f64() * 1000.0,
        readback.as_secs_f64() * 1000.0 / submitted_frames.max(1) as f64
    );
    println!(
        "分段耗时：抓屏 {:.1} ms，转换 {:.1} ms，送帧 {:.1} ms，收码流 {:.1} ms",
        capture_time.as_secs_f64() * 1000.0,
        convert_time.as_secs_f64() * 1000.0,
        submit_time.as_secs_f64() * 1000.0,
        poll_time.as_secs_f64() * 1000.0
    );

    finish(encoder, stats)
}

/// 合成变化画面路径：不依赖桌面是否变化，直接喂编码器真实的新帧。
///
/// 这条路径回答的问题只有一个：在给定分辨率下，这块 GPU 的硬件编码器
/// 到底能稳定吞下多少帧。桌面静止时 DXGI 不出新帧，测不出这个上限。
fn run_synthetic(
    capture: &DxgiCapture,
    width: u32,
    height: u32,
    force_software: bool,
    sample_seconds: u64,
    motion: SyntheticMotion,
    bitrate_bps: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = MfEncoderConfig::new(width, height, DEFAULT_FPS, bitrate_bps);
    let mut encoder = if force_software {
        ScreenEncoder::new_software(capture.device(), capture.context(), config)?
    } else {
        ScreenEncoder::new(capture.device(), capture.context(), config)?
    };
    print_encoder(&encoder);

    let width_usize = width as usize;
    let height_usize = height as usize;
    let nv12_len = width_usize * height_usize * 3 / 2;
    println!(
        "合成模式：输入 {}x{}，NV12 {} 字节/帧，采样 {} s，目标码率 {} bps",
        width, height, nv12_len, sample_seconds, bitrate_bps
    );

    // 预生成滚动源图，每帧只做行级拷贝；逐帧逐像素写入会让合成器自己成为瓶颈。
    let mut fill = SyntheticFill::new(motion, width_usize, height_usize);
    let mut nv12 = vec![0u8; nv12_len];

    // 硬件路径必须走 MF 内存缓冲；软件路径直接吃 CPU 切片。
    let mut pool = SyntheticBuffers::new(SYNTHETIC_BUFFER_POOL, nv12_len)?;

    let frame_duration_100ns = TIME_UNITS_PER_SECOND / DEFAULT_FPS as i64;
    let start = Instant::now();
    let mut stats = PacketStats::default();
    let mut submitted_frames: u64 = 0;
    let mut fill_time = Duration::ZERO;
    let mut submit_time = Duration::ZERO;
    let mut poll_time = Duration::ZERO;
    let mut last_submit_at: Option<Instant> = None;
    let mut submit_gap_sum = Duration::ZERO;
    let mut submit_gap_max = Duration::ZERO;
    let mut last_progress = start;

    while start.elapsed() < Duration::from_secs(sample_seconds) {
        let poll_start = Instant::now();
        stats.absorb(encoder.poll(Duration::ZERO)?);
        poll_time += poll_start.elapsed();

        if !encoder.needs_input() {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }

        let fill_start = Instant::now();
        fill.fill(&mut nv12, submitted_frames);
        fill_time += fill_start.elapsed();

        let timestamp = submitted_frames as i64 * frame_duration_100ns;
        let submit_start = Instant::now();
        let accepted = match &mut encoder {
            ScreenEncoder::Hardware(hardware) => {
                // 硬件编码器只收 MF 缓冲：先把合成帧拷进池里的缓冲再送。
                let buffer = pool.next();
                write_nv12(&buffer, &nv12)?;
                hardware.try_submit_buffer(&buffer, timestamp)?
            }
            ScreenEncoder::Software(software) => software.try_submit_nv12(&nv12, timestamp)?,
        };
        submit_time += submit_start.elapsed();
        if accepted {
            if let Some(previous) = last_submit_at {
                let gap = submit_start - previous;
                submit_gap_sum += gap;
                submit_gap_max = submit_gap_max.max(gap);
            }
            last_submit_at = Some(submit_start);
            submitted_frames += 1;
        }

        if last_progress.elapsed() >= PROGRESS_INTERVAL {
            last_progress = Instant::now();
            println!(
                "[{:>3.1}s] 送编码 {}，出段 {}，空输出 {}，垃圾输出 {}",
                start.elapsed().as_secs_f64(),
                submitted_frames,
                stats.segments,
                encoder.empty_outputs(),
                encoder.garbage_outputs()
            );
        }
    }

    let loop_elapsed = start.elapsed();
    let (drained, drain_elapsed) = drain_encoder(&mut encoder, &mut stats)?;

    let elapsed = loop_elapsed.as_secs_f64();
    let total_elapsed = (loop_elapsed + drain_elapsed).as_secs_f64();
    let empty_outputs = encoder.empty_outputs();
    // 与硬件路径同一口径：垃圾样本单独列，不并入空输出。
    let garbage_outputs = encoder.garbage_outputs();
    let gap_count = submitted_frames.saturating_sub(1).max(1);

    println!(
        "统计：送编码 {} 帧（{:.1} fps），输出 {} 段（关键帧 {}），空输出 {}，垃圾输出 {}，共 {} 字节",
        submitted_frames,
        submitted_frames as f64 / elapsed,
        stats.segments,
        stats.keyframes,
        empty_outputs,
        garbage_outputs,
        stats.bytes
    );
    println!(
        "编码输出事件帧率：(段 {} + 空输出 {}) / {:.2} s = {:.1} fps（另计垃圾输出 {} 段，不算正常出帧）",
        stats.segments,
        empty_outputs,
        total_elapsed,
        (stats.segments + empty_outputs) as f64 / total_elapsed,
        garbage_outputs
    );
    println!(
        "有效码流帧率：{:.1} fps（{} 段 / {:.2} s）",
        stats.segments as f64 / elapsed,
        stats.segments,
        elapsed
    );
    println!(
        "排空：{} 段 / {:.1} ms；内部计数 frames_submitted={} packets_emitted={}",
        drained,
        drain_elapsed.as_secs_f64() * 1000.0,
        encoder.frames_submitted(),
        encoder.packets_emitted()
    );
    println!(
        "送帧间隔：平均 {:.1} ms，最大 {:.1} ms（{:.1} fps）",
        submit_gap_sum.as_secs_f64() * 1000.0 / gap_count as f64,
        submit_gap_max.as_secs_f64() * 1000.0,
        gap_count as f64 / submit_gap_sum.as_secs_f64().max(f64::EPSILON)
    );
    println!(
        "合成耗时：填充 {:.1} ms，送帧 {:.1} ms，收码流 {:.1} ms",
        fill_time.as_secs_f64() * 1000.0,
        submit_time.as_secs_f64() * 1000.0,
        poll_time.as_secs_f64() * 1000.0
    );

    finish(&encoder, stats)
}

/// 打印编码器选择结果。
fn print_encoder(encoder: &ScreenEncoder) {
    println!(
        "编码路径：{}（{}），Profile {}，序列头 {} 字节，输入缓冲池 {}",
        if encoder.is_hardware() { "硬件" } else { "软件兜底" },
        encoder.encoder_name(),
        encoder.profile(),
        encoder.sequence_header_len(),
        encoder.input_buffer_pool()
    );
}

/// 采样结束后持续排空编码器，把积压在队列里的帧全部收回来。
///
/// 返回（排空到的段数，排空耗时）。这一步是区分「编码器真的只有 6 fps」
/// 和「队列里还压着上百帧、5 秒窗口提前截断」的唯一手段。
fn drain_encoder(
    encoder: &mut ScreenEncoder,
    stats: &mut PacketStats,
) -> Result<(u64, Duration), Box<dyn std::error::Error>> {
    let drain_start = Instant::now();
    let mut drained = 0u64;
    let mut idle_rounds = 0u32;
    loop {
        let packets = encoder.poll(DRAIN_POLL_INTERVAL)?;
        if packets.is_empty() {
            idle_rounds += 1;
            if idle_rounds >= DRAIN_IDLE_ROUNDS {
                break;
            }
        } else {
            idle_rounds = 0;
            drained += packets.len() as u64;
            stats.absorb(packets);
        }
        if drain_start.elapsed() >= DRAIN_TIMEOUT {
            println!("警告：排空超过 {} s，强制结束", DRAIN_TIMEOUT.as_secs());
            break;
        }
    }
    Ok((drained, drain_start.elapsed()))
}

/// 打印首段码流检查结果并落盘。
fn finish(encoder: &ScreenEncoder, stats: PacketStats) -> Result<(), Box<dyn std::error::Error>> {
    match &stats.first {
        Some(bytes) => {
            let annex_b = bytes.len() >= 4
                && bytes[0] == 0
                && bytes[1] == 0
                && bytes[2] == 0
                && bytes[3] == 1;
            println!(
                "首段 {} 字节，Annex-B 起始码={}，SPS={}，PPS={}，IDR={}",
                bytes.len(),
                annex_b,
                contains_nal(bytes, 7),
                contains_nal(bytes, 8),
                contains_nal(bytes, 5)
            );
            println!("首 16 字节：{:02X?}", &bytes[..bytes.len().min(16)]);
        }
        None => println!("警告：没有产出任何码流"),
    }

    let output_path =
        if encoder.is_hardware() { HARDWARE_OUTPUT_PATH } else { SOFTWARE_OUTPUT_PATH };
    std::fs::write(output_path, &stats.stream)?;
    println!("码流已写入 {}（{} 字节）", output_path, stats.stream.len());
    Ok(())
}

/// 合成路径的 MF 内存缓冲池。
struct SyntheticBuffers {
    /// 轮转使用的缓冲。
    buffers: Vec<IMFMediaBuffer>,
    /// 下一次取用的下标。
    next_index: usize,
}

impl SyntheticBuffers {
    /// 预分配指定数量的缓冲。
    fn new(count: usize, capacity: usize) -> Result<Self, Box<dyn std::error::Error>> {
        let mut buffers = Vec::with_capacity(count.max(1));
        for _ in 0..count.max(1) {
            // SAFETY: 只是创建一个 Media Foundation 内存缓冲，不接触外部指针。
            buffers.push(unsafe { MFCreateMemoryBuffer(capacity as u32)? });
        }
        Ok(Self { buffers, next_index: 0 })
    }

    /// 取下一个缓冲（返回 COM 引用，克隆只增加引用计数）。
    fn next(&mut self) -> IMFMediaBuffer {
        let buffer = self.buffers[self.next_index].clone();
        self.next_index = (self.next_index + 1) % self.buffers.len();
        buffer
    }
}

/// 把合成 NV12 写进 MF 缓冲。
fn write_nv12(buffer: &IMFMediaBuffer, nv12: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let mut data_ptr: *mut u8 = std::ptr::null_mut();
    let mut max_len = 0u32;
    let mut current_len = 0u32;
    // SAFETY: 三个输出指针都指向本栈变量；buffer 在 Unlock 前保持有效。
    unsafe {
        buffer.Lock(&mut data_ptr, Some(&mut max_len), Some(&mut current_len))?;
    }
    if data_ptr.is_null() || (max_len as usize) < nv12.len() {
        unsafe { buffer.Unlock()? };
        return Err("合成缓冲容量不足".into());
    }
    // SAFETY: MF 保证 [data_ptr, data_ptr + max_len) 在 Unlock 前可写。
    unsafe {
        std::ptr::copy_nonoverlapping(nv12.as_ptr(), data_ptr, nv12.len());
        buffer.Unlock()?;
        // 长度必须在解锁后写回，MF 要求 SetCurrentLength 处于解锁状态。
        buffer.SetCurrentLength(nv12.len() as u32)?;
    }
    Ok(())
}

/// 合成画面内容模式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SyntheticMotion {
    /// 接近真实桌面：整幅源图逐帧斜向滚动，亮度与色度同时变化。
    Desktop,
    /// 最坏情况：每帧整幅随机噪声，运动量与码率都拉满。
    Noise,
}

/// 合成画面生成器。
///
/// 预先铺好一张 `2 * 宽 × (高 + 一个平铺周期)` 的滚动源图，每帧只做
/// 行级拷贝：1440 行 × 3440 字节 ≈ 5 MB，memcpy 耗时在 1 ms 内，
/// 不会让合成器本身成为帧率瓶颈。旧实现只横向平移一行条纹、色度恒为
/// 128，测出来的是「编码器如何对待近乎重复的帧」，不是真实吞吐。
struct SyntheticFill {
    /// 内容模式：滚动桌面 / 满幅噪声。
    motion: SyntheticMotion,
    /// 亮度滚动源图，长度 `2 * width * (height + tile)`，每行 2 倍宽，
    /// 横向偏移时不需要回绕拷贝。
    luma_source: Vec<u8>,
    /// 色度滚动源图，长度 `width * (height / 2 + tile / 2)`。
    chroma_source: Vec<u8>,
    /// 目标宽度（像素）。
    width: usize,
    /// 目标高度（行）。
    height: usize,
}

impl SyntheticFill {
    /// 按目标尺寸预生成滚动源图。
    fn new(motion: SyntheticMotion, width: usize, height: usize) -> Self {
        let mut generator = SyntheticFill {
            motion,
            luma_source: Vec::new(),
            chroma_source: Vec::new(),
            width,
            height,
        };
        if motion == SyntheticMotion::Desktop {
            generator.build_desktop_sources();
        }
        generator
    }

    /// 建立桌面模式的滚动源图：用固定种子生成一块高熵瓦片，再平铺成
    /// 比目标尺寸多一个周期的画布，供每帧任意偏移取窗口。
    fn build_desktop_sources(&mut self) {
        // 亮度源图行跨度取两倍宽度，最右偏移也不会越界。
        let luma_stride = self.width * 2;
        let luma_rows = self.height + SYNTHETIC_TILE;
        let mut state = SYNTHETIC_SEED;
        let mut tile = vec![0u8; SYNTHETIC_TILE * SYNTHETIC_TILE];
        for value in tile.iter_mut() {
            *value = (xorshift64(&mut state) >> 24) as u8;
        }
        self.luma_source = vec![0u8; luma_stride * luma_rows];
        for row in 0..luma_rows {
            let source_tile_row = (row % SYNTHETIC_TILE) * SYNTHETIC_TILE;
            let start = row * luma_stride;
            for column in 0..luma_stride {
                let tile_column = column % SYNTHETIC_TILE;
                self.luma_source[start + column] = tile[source_tile_row + tile_column];
            }
        }

        // 色度按 2x2 采样，行列各减半；平铺周期同样减半。
        let chroma_stride = self.width;
        let chroma_rows = self.height / 2 + SYNTHETIC_TILE / 2;
        let mut chroma_tile = vec![0u8; SYNTHETIC_TILE * SYNTHETIC_TILE];
        for value in chroma_tile.iter_mut() {
            *value = (xorshift64(&mut state) >> 24) as u8;
        }
        let half_tile = SYNTHETIC_TILE / 2;
        self.chroma_source = vec![0u8; chroma_stride * chroma_rows];
        for row in 0..chroma_rows {
            let source_tile_row = (row % half_tile) * SYNTHETIC_TILE;
            let start = row * chroma_stride;
            for column in 0..chroma_stride {
                let tile_column = (column % half_tile) * 2;
                self.chroma_source[start + column] = chroma_tile[source_tile_row + tile_column];
            }
        }
    }

    /// 合成第 `frame_index` 帧到 `nv12`。
    fn fill(&mut self, nv12: &mut [u8], frame_index: u64) {
        match self.motion {
            SyntheticMotion::Desktop => self.fill_desktop(nv12, frame_index),
            SyntheticMotion::Noise => self.fill_noise(nv12, frame_index),
        }
    }

    /// 桌面模式：按帧号算偏移，从滚动源图逐行取窗口。
    fn fill_desktop(&mut self, nv12: &mut [u8], frame_index: u64) {
        let width = self.width;
        let height = self.height;
        let y_len = width * height;
        let stride = width * 2;
        let phase_x = frame_index as usize * SYNTHETIC_STEP_X % SYNTHETIC_TILE;
        let phase_y = frame_index as usize * SYNTHETIC_STEP_Y % SYNTHETIC_TILE;
        for row in 0..height {
            let source_row = row + phase_y;
            let start = source_row * stride + phase_x;
            let target = row * width;
            nv12[target..target + width].copy_from_slice(&self.luma_source[start..start + width]);
        }
        let chroma_rows = height / 2;
        for row in 0..chroma_rows {
            let source_row = row + phase_y / 2;
            let start = source_row * width + phase_x / 2;
            let target = y_len + row * width;
            nv12[target..target + width].copy_from_slice(&self.chroma_source[start..start + width]);
        }
    }

    /// 噪声模式：整幅用 xorshift 填满，每帧内容完全不同。
    fn fill_noise(&mut self, nv12: &mut [u8], frame_index: u64) {
        // 每帧先扰动种子，保证同一帧号在不同采样里也不重复。
        let mut state = SYNTHETIC_SEED ^ frame_index.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        // 一次写 8 字节，7.4 MB 的整帧填充保持在毫秒级。
        let mut chunks = nv12.chunks_exact_mut(8);
        for chunk in &mut chunks {
            chunk.copy_from_slice(&xorshift64(&mut state).to_le_bytes());
        }
        let remainder = chunks.into_remainder();
        if !remainder.is_empty() {
            let tail = xorshift64(&mut state).to_le_bytes();
            remainder.copy_from_slice(&tail[..remainder.len()]);
        }
    }
}

/// xorshift64 伪随机数：合成画面只需要高质量、无依赖的字节流。
fn xorshift64(state: &mut u64) -> u64 {
    let mut value = *state;
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *state = value;
    value
}

/// 读取 `--name value` 形式的参数值。
fn option_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|argument| argument == name).and_then(|index| args.get(index + 1)).cloned()
}

/// NV12 尺寸必须是偶数且不小于 2。
fn align_even(value: u32) -> u32 {
    value.max(2) & !1
}

/// 在 Annex-B 码流里查找指定 NAL 类型。
fn contains_nal(data: &[u8], nal_type: u8) -> bool {
    let mut index = 0usize;
    while index + 3 < data.len() {
        if data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1 {
            let header = index + 3;
            if header < data.len() && data[header] & NAL_TYPE_MASK == nal_type {
                return true;
            }
            index = header;
        } else {
            index += 1;
        }
    }
    false
}

/// 保持 `ID3D11Device` / `ID3D11DeviceContext` 的导入不因重构变成未使用。
#[allow(dead_code)]
fn _assert_device_types(_device: &ID3D11Device, _context: &ID3D11DeviceContext) {}
