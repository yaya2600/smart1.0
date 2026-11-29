//! 无 UI 的 RDP 现场排障探针：直连一台主机，只打协议日志与声音块长度。
//!
//! 用途：验证 RDPSND 是否真的从服务端下发，避免在 Tauri 界面上反复猜测。
//! 账号来自环境变量，不写进仓库：
//!   SMARTLINK_RDP_HOST / SMARTLINK_RDP_PORT / SMARTLINK_RDP_USER / SMARTLINK_RDP_PASS
//! 可选 SMARLINK_RDP_DOMAIN、SMARTLINK_RDP_SECONDS（默认 180）。

use std::env;
use std::time::{Duration, Instant};

use smartlink_core::remote::rdp::{RdpConnectOptions, RdpConnection};

/// 单次等帧超时：给事件循环留出让出点，音频分支才能在同一轮被轮询到。
const FRAME_WAIT: Duration = Duration::from_millis(200);
/// 单次等声音超时：短超时只是为了让循环能回到帧分支。
const AUDIO_WAIT: Duration = Duration::from_millis(10);
/// 默认观察时长（秒）。
const DEFAULT_SECONDS: u64 = 180;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("smartlink_remote=info")),
        )
        .with_target(true)
        .init();

    let host = env::var("SMARTLINK_RDP_HOST")?;
    let port = env::var("SMARTLINK_RDP_PORT").map_or(Ok(3389_u16), |v| v.parse())?;
    let username = env::var("SMARTLINK_RDP_USER")?;
    let password = env::var("SMARTLINK_RDP_PASS")?;
    let domain = env::var("SMARTLINK_RDP_DOMAIN").ok().filter(|v| !v.is_empty());
    let seconds = env::var("SMARTLINK_RDP_SECONDS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_SECONDS);

    println!("probe: connect {host}:{port} user={username} seconds={seconds}");
    let options = RdpConnectOptions {
        host: host.clone(),
        port,
        username,
        password,
        domain,
        width: 1280,
        height: 720,
    };
    let connection = RdpConnection::connect(0, options).await?;

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut frames = 0_u64;
    let mut audio_blocks = 0_u64;
    let mut audio_bytes = 0_u64;
    let mut last_report = Instant::now();

    while Instant::now() < deadline && connection.is_alive() {
        if connection.next_frame(FRAME_WAIT).await?.is_some() {
            frames += 1;
        }
        if let Some(block) = connection.next_audio(AUDIO_WAIT).await? {
            audio_blocks += 1;
            audio_bytes += block.len() as u64;
            let head: String = block.iter().take(8).map(|b| format!("{b:02x}")).collect();
            println!("probe: AUDIO block #{} len={} head={head}", audio_blocks, block.len());
        }
        if last_report.elapsed() >= Duration::from_secs(10) {
            last_report = Instant::now();
            println!(
                "probe: frames={frames} audio_blocks={audio_blocks} audio_bytes={audio_bytes}"
            );
        }
    }

    println!("probe: done frames={frames} audio_blocks={audio_blocks} audio_bytes={audio_bytes}");
    let _ = connection.close().await;
    Ok(())
}
