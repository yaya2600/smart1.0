//! 排障探针：验证「AMD 硬件编码器直读显存只出 1 帧」是否由输入格式引起。
//!
//! 对照实验：
//! - `mf_encoder_probe`（强制硬件）：输入是 D3D11 纹理包成的 MF 样本，
//!   5 秒送 274 帧只取回 1 段码流，其余输出样本长度为 0；
//! - 本探针：同一台机器、同一个编码器，改为先把 NV12 纹理回读到 CPU，
//!   再用普通 `IMFMediaBuffer` 送帧。
//!
//! 判据：若输出段数接近送帧数（>= 80%），说明空样本来自「显存直读输入」，
//! 硬件路径应改走「回读 + 内存样本」；若仍然只出 1 段，说明是编码器本身
//! 在该会话/驱动组合下不可用。
//!
//! 运行：
//! `cargo run -p specter --release --example screen_hw_memory_probe --target x86_64-pc-windows-msvc`
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use specter::screen::{
    CaptureOutcome, DEFAULT_BITRATE_BPS, DEFAULT_FPS, DxgiCapture, MfEncoderConfig, MfH264Encoder,
    MfSoftwareH264Encoder, Nv12Converter,
};

/// 采样时长，单位秒。
const SAMPLE_SECONDS: u64 = 5;

/// Media Foundation 时间单位：1 秒 = 10,000,000 个 100 纳秒。
const TIME_UNITS_PER_SECOND: i64 = 10_000_000;

/// 输出段数占送帧数的最低比例（百分比）：低于它判为「硬件路径不可用」。
const MIN_OUTPUT_RATIO_PERCENT: u64 = 80;

fn main() -> Result<(), Box<dyn std::error::Error>> {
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
    let config = MfEncoderConfig::new(
        converter.width(),
        converter.height(),
        DEFAULT_FPS,
        DEFAULT_BITRATE_BPS,
    );

    // 软件编码器在这里只当「回读工具」用：借用它已经写好的
    // GPU→STAGING→CPU 逐行拷贝逻辑，避免探针另写一份。
    let software = MfSoftwareH264Encoder::new(capture.device(), capture.context(), config)?;
    let mut hardware = MfH264Encoder::new(capture.device(), config)?;
    println!(
        "硬件编码器：{}，Profile {}，输入缓冲 {} 字节",
        hardware.encoder_name(),
        hardware.profile(),
        config.width as usize * config.height as usize * 3 / 2
    );

    let frame_duration_100ns = TIME_UNITS_PER_SECOND / DEFAULT_FPS as i64;
    let start = Instant::now();
    let mut last_slot: Option<usize> = None;
    let mut submitted: u64 = 0;
    let mut packets: u64 = 0;
    let mut empty_polls: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut readback_time = Duration::ZERO;

    while start.elapsed() < Duration::from_secs(SAMPLE_SECONDS) {
        // 先收事件：只有收到 NeedInput 才能送下一帧。
        for packet in hardware.poll(Duration::ZERO)? {
            packets += 1;
            total_bytes += packet.data.len() as u64;
        }
        if !hardware.needs_input() {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }

        if let CaptureOutcome::Frame(frame) = capture.acquire_with_timeout(5)? {
            let converted = converter.convert(frame.texture());
            capture.release()?;
            last_slot = Some(converted?);
        }

        let Some(slot) = last_slot else { continue };
        let Some(texture) = converter.texture(slot) else { continue };

        let readback_start = Instant::now();
        let buffer = software.copy_texture_to_memory_buffer(texture, 0)?;
        readback_time += readback_start.elapsed();

        let timestamp = submitted as i64 * frame_duration_100ns;
        if hardware.try_submit_buffer(&buffer, timestamp)? {
            submitted += 1;
        } else {
            empty_polls += 1;
        }
    }

    // 收尾：再等 200ms，把编码器内部最后几帧取出来。
    for packet in hardware.poll(Duration::from_millis(200))? {
        packets += 1;
        total_bytes += packet.data.len() as u64;
    }

    let elapsed = start.elapsed().as_secs_f64();
    let ratio = if submitted == 0 { 0 } else { packets * 100 / submitted };
    println!(
        "送帧 {submitted} 帧，输出 {packets} 段，输出率 {ratio}%，共 {total_bytes} 字节，耗时 {elapsed:.1} 秒"
    );
    println!(
        "回读累计 {:.1} ms，平均 {:.2} ms/帧；未受理 {empty_polls} 次",
        readback_time.as_secs_f64() * 1000.0,
        readback_time.as_secs_f64() * 1000.0 / submitted.max(1) as f64
    );
    if ratio >= MIN_OUTPUT_RATIO_PERCENT {
        println!("结论：内存样本路径可用，硬件编码可以走「回读 + 内存样本」。");
    } else {
        println!("结论：内存样本仍然吐不出码流，问题不在输入格式。");
    }
    Ok(())
}
