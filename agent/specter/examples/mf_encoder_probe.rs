//! 手工验证 S6/S7：DXGI 采集 → GPU 转 NV12 → MF H.264 编码。
//!
//! 运行（默认硬件优先、失败自动降级）：
//! `cargo run -p specter --example mf_encoder_probe --target x86_64-pc-windows-msvc`
//!
//! 强制软件兜底（验证 S7）：
//! `cargo run -p specter --example mf_encoder_probe --target x86_64-pc-windows-msvc -- --software`
//!
//! 判定标准：
//! - 能枚举并配置成功一个硬件编码器；
//! - 5 秒内持续产出码流，帧率接近 30；
//! - 第一段码流以 Annex-B 起始码开头，并且包含 SPS + PPS + IDR；
//! - 码流整体落盘，可用外部播放器（或 master 侧解码器）复核。
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use specter::screen::{
    CaptureOutcome, DEFAULT_BITRATE_BPS, DEFAULT_FPS, DxgiCapture, MfEncoderConfig, Nv12Converter,
    ScreenEncoder,
};

/// 采样时长，单位秒。
const SAMPLE_SECONDS: u64 = 5;

/// 硬件路径的码流落盘路径，便于用播放器复核。
const HARDWARE_OUTPUT_PATH: &str = r"D:\claude\_mf_encoder_probe.h264";

/// 软件兜底路径的码流落盘路径，与硬件分开，方便对比画质与体积。
const SOFTWARE_OUTPUT_PATH: &str = r"D:\claude\_mf_software_probe.h264";

/// Media Foundation 时间单位：1 秒 = 10,000,000 个 100 纳秒。
const TIME_UNITS_PER_SECOND: i64 = 10_000_000;

/// H.264 NAL 类型掩码。
const NAL_TYPE_MASK: u8 = 0x1F;

/// 主函数。
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 诊断期间打开 tracing：编码器事件与降级原因只写日志，不干扰控制台统计。
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    let mut capture = DxgiCapture::new()?;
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

    let config = MfEncoderConfig::new(
        converter.width(),
        converter.height(),
        DEFAULT_FPS,
        DEFAULT_BITRATE_BPS,
    );
    // `--software` 强制软件路径，用于单独验证 S7；默认先试硬件、失败自动降级。
    let force_software = std::env::args().any(|argument| argument == "--software");
    let mut encoder = if force_software {
        ScreenEncoder::new_software(capture.device(), capture.context(), config)?
    } else {
        ScreenEncoder::new(capture.device(), capture.context(), config)?
    };
    println!(
        "编码路径：{}（{}），Profile {}，序列头 {} 字节",
        if encoder.is_hardware() { "硬件" } else { "软件兜底" },
        encoder.encoder_name(),
        encoder.profile(),
        encoder.sequence_header_len()
    );

    let frame_duration_100ns = TIME_UNITS_PER_SECOND / DEFAULT_FPS as i64;
    let start = Instant::now();

    let mut last_slot: Option<usize> = None;
    let mut captured_frames: u64 = 0;
    let mut submitted_frames: u64 = 0;
    let mut access_lost_count: u32 = 0;
    let mut packet_count: u64 = 0;
    let mut keyframe_count: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut stream: Vec<u8> = Vec::new();
    let mut first_packet: Option<Vec<u8>> = None;
    // 分段计时：定位「帧率上不去」是抓屏、转换、送帧还是收码流造成的。
    let mut capture_time = Duration::ZERO;
    let mut convert_time = Duration::ZERO;
    let mut submit_time = Duration::ZERO;
    let mut poll_time = Duration::ZERO;
    // 成功送帧的间隔统计：平均间隔约等于 1/编码帧率。
    let mut last_submit_at: Option<Instant> = None;
    let mut submit_gap_sum = Duration::ZERO;
    let mut submit_gap_max = Duration::ZERO;

    while start.elapsed() < Duration::from_secs(SAMPLE_SECONDS) {
        // 先收事件：NeedInput 决定何时能送帧，HaveOutput 给出码流。
        let poll_start = Instant::now();
        let packets = encoder.poll(Duration::ZERO)?;
        poll_time += poll_start.elapsed();
        for packet in packets {
            packet_count += 1;
            total_bytes += packet.data.len() as u64;
            if packet.keyframe {
                keyframe_count += 1;
            }
            if first_packet.is_none() {
                first_packet = Some(packet.data.clone());
            }
            stream.extend_from_slice(&packet.data);
        }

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

        // 不在应用层叠加 30fps 节流：AMDh264Encoder 会按输入类型里
        // 声明的帧率自行节流（实测送帧间隔 33.3ms）。应用层再等一拍，
        // 会把每帧 2ms 的抓屏/转换耗时算进间隔，30fps 反而掉到 28fps。
        // 若将来遇到不节流的驱动，再加「距上次送帧不足一拍就跳过」的
        // 最小间隔保护即可。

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
                capture = DxgiCapture::new()?;
                converter = Nv12Converter::new(
                    capture.device(),
                    capture.context(),
                    capture.width(),
                    capture.height(),
                    capture.rotation(),
                )?;
                encoder = if force_software {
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
                let accepted = encoder.try_submit(texture, timestamp)?;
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
    }

    // 循环计时只算采样窗口，不把最后 200ms 的收尾等待算进帧率。
    let loop_elapsed = start.elapsed();
    // 再收一次，避免最后一帧还留在编码器里。
    for packet in encoder.poll(Duration::from_millis(200))? {
        packet_count += 1;
        total_bytes += packet.data.len() as u64;
        if packet.keyframe {
            keyframe_count += 1;
        }
        if first_packet.is_none() {
            first_packet = Some(packet.data.clone());
        }
        stream.extend_from_slice(&packet.data);
    }

    let elapsed = loop_elapsed.as_secs_f64();
    println!(
        "统计：抓屏 {} 帧，送编码 {} 帧，输出 {} 段（关键帧 {}），共 {} 字节，{:.1} fps，访问丢失 {} 次",
        captured_frames,
        submitted_frames,
        packet_count,
        keyframe_count,
        total_bytes,
        packet_count as f64 / elapsed,
        access_lost_count
    );
    println!(
        "内部计数：frames_submitted={} packets_emitted={}",
        encoder.frames_submitted(),
        encoder.packets_emitted()
    );
    let gap_count = submitted_frames.saturating_sub(1).max(1);
    println!(
        "送帧间隔：平均 {:.1} ms，最大 {:.1} ms",
        submit_gap_sum.as_secs_f64() * 1000.0 / gap_count as f64,
        submit_gap_max.as_secs_f64() * 1000.0
    );
    let readback = encoder.copy_back_elapsed();
    println!(
        "GPU 回读耗时（软件路径；硬件恒为 0）：累计 {:.1} ms，平均 {:.2} ms/帧",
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

    match first_packet {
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
                contains_nal(&bytes, 7),
                contains_nal(&bytes, 8),
                contains_nal(&bytes, 5)
            );
            println!("首 16 字节：{:02X?}", &bytes[..bytes.len().min(16)]);
        }
        None => println!("警告：没有产出任何码流"),
    }

    let output_path =
        if encoder.is_hardware() { HARDWARE_OUTPUT_PATH } else { SOFTWARE_OUTPUT_PATH };
    std::fs::write(output_path, &stream)?;
    println!("码流已写入 {}（{} 字节）", output_path, stream.len());
    Ok(())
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
