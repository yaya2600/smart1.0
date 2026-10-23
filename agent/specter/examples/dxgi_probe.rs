//! 手工验证 S4：DXGI 主屏采集。
//!
//! 运行：`cargo run -p specter --example dxgi_probe --target x86_64-pc-windows-msvc`
//! 采样 5 秒，打印帧数、丢帧累积、会话失效次数，用来确认真实桌面上能稳定取帧。

use std::time::{Duration, Instant};

use specter::screen::{CaptureOutcome, DxgiCapture};

/// 默认采样时长，单位秒。5 秒足够覆盖一次静止桌面与若干次刷新。
const DEFAULT_SAMPLE_SECONDS: u64 = 5;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 允许用第一个命令行参数覆盖采样时长，方便一边操作桌面一边长时间观察。
    let sample_seconds = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(DEFAULT_SAMPLE_SECONDS);
    let mut capture = DxgiCapture::new()?;
    println!("采集就绪: {}x{}，采样 {} 秒", capture.width(), capture.height(), sample_seconds);

    let start = Instant::now();
    let mut frames: u64 = 0;
    let mut idle_polls: u64 = 0;
    let mut access_lost: u64 = 0;
    let mut accumulated_sum: u64 = 0;
    let mut accumulated_max: u32 = 0;
    let mut protected_frames: u64 = 0;

    while start.elapsed() < Duration::from_secs(sample_seconds) {
        match capture.acquire()? {
            CaptureOutcome::Frame(frame) => {
                frames += 1;
                let accumulated = frame.accumulated_frames();
                accumulated_sum += u64::from(accumulated);
                accumulated_max = accumulated_max.max(accumulated);
                if frame.protected_content_masked_out() {
                    protected_frames += 1;
                }
                capture.release()?;
            }
            CaptureOutcome::NoChange => idle_polls += 1,
            CaptureOutcome::AccessLost => {
                access_lost += 1;
                capture = DxgiCapture::new()?;
            }
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!("采样 {:.2}s", elapsed);
    println!("抓到帧数: {}", frames);
    println!("无变化轮询: {}", idle_polls);
    println!("会话重建次数: {}", access_lost);
    println!(
        "累积刷新: 平均 {:.2} / 最大 {}",
        accumulated_sum as f64 / frames.max(1) as f64,
        accumulated_max
    );
    println!("受保护内容帧: {}", protected_frames);
    println!("平均帧率: {:.1} fps", frames as f64 / elapsed);
    Ok(())
}
