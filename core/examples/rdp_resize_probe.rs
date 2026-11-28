//! 临时探针：验证 RDP DisplayControl 缩放是否真的下发到远端。
//!
//! 用法：`cargo run -p smartlink-core --example rdp_resize_probe -- <host> <user> <pass> [w1] [h1] [w2] [h2]`
//! 退出码：0 = 远端尺寸已变；1 = 连不上或缩放没生效。

use std::time::Duration;

use smartlink_core::remote::rdp::{RdpConnectOptions, RdpConnection};

/// 等首帧的上限。
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(20);
/// 单次轮询等待。
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 缩放后等远端重建激活的上限。
const RESIZE_TIMEOUT: Duration = Duration::from_secs(20);
/// 默认起始尺寸。
const DEFAULT_WIDTH: u16 = 1280;
const DEFAULT_HEIGHT: u16 = 720;
/// 默认目标尺寸。
const TARGET_WIDTH: u16 = 1600;
const TARGET_HEIGHT: u16 = 900;

#[tokio::main]
async fn main() {
    // 让会话层的 info 日志（含 DisplayControl 能力与缩放下发）打到控制台，
    // 探针的 PASS/FAIL 只看帧尺寸，日志用来解释“为什么”。
    let filter = std::env::var("RUST_LOG")
        .unwrap_or_else(|_| "smartlink_remote=info,smartlink_core=info".to_owned());
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("用法: rdp_resize_probe <host> <user> <pass> [w1] [h1] [w2] [h2]");
        std::process::exit(2);
    }
    let host = args[1].clone();
    let username = args[2].clone();
    let password = args[3].clone();
    let parse = |index: usize, fallback: u16| -> u16 {
        args.get(index).and_then(|value| value.parse().ok()).unwrap_or(fallback)
    };
    let start_width = parse(4, DEFAULT_WIDTH);
    let start_height = parse(5, DEFAULT_HEIGHT);
    let target_width = parse(6, TARGET_WIDTH);
    let target_height = parse(7, TARGET_HEIGHT);

    let options = RdpConnectOptions {
        host: host.clone(),
        port: 3389,
        username,
        password,
        domain: None,
        width: start_width,
        height: start_height,
    };
    println!("[probe] 连接 {host}:3389 起始 {}x{}", start_width, start_height);
    let connection = match RdpConnection::connect(options).await {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("[probe] 建连失败: {error}");
            std::process::exit(1);
        }
    };

    let first = match wait_frame(&connection, FIRST_FRAME_TIMEOUT).await {
        Some(frame) => frame,
        None => {
            eprintln!("[probe] 首帧超时");
            let _ = connection.close().await;
            std::process::exit(1);
        }
    };
    println!("[probe] 首帧 {}x{} seq={}", first.width, first.height, first.sequence);
    let base_sequence = first.sequence;

    // 真机上 DisplayControl 能力包要等登录桌面后才到（实测约 2 秒）。
    // 用环境变量把请求推迟，验证“能力到达后再下发”是否生效。
    let delay_ms: u64 =
        std::env::var("RDP_PROBE_DELAY_MS").ok().and_then(|value| value.parse().ok()).unwrap_or(0);
    if delay_ms > 0 {
        println!("[probe] 推迟 {delay_ms}ms 再请求缩放（等 DisplayControl 能力包）");
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    println!("[probe] 请求缩放 -> {target_width}x{target_height}");
    if let Err(error) = connection.resize(target_width, target_height).await {
        eprintln!("[probe] 缩放命令失败: {error}");
        let _ = connection.close().await;
        std::process::exit(1);
    }

    let mut changed = false;
    let mut last_sequence = base_sequence;
    let deadline = tokio::time::Instant::now() + RESIZE_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        match connection.next_frame(POLL_INTERVAL).await {
            Ok(Some(frame)) => {
                last_sequence = frame.sequence;
                let matched = frame.width == target_width && frame.height == target_height;
                println!(
                    "[probe] 帧 {}x{} seq={}{}",
                    frame.width,
                    frame.height,
                    frame.sequence,
                    if matched { "  <== 目标尺寸" } else { "" }
                );
                if matched {
                    changed = true;
                    break;
                }
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("[probe] 会话中断: {error}");
                break;
            }
        }
    }

    println!("[probe] 缩放后最后帧序号 {last_sequence}");
    let _ = connection.close().await;
    if changed {
        println!("[probe] PASS：远端尺寸已改为 {target_width}x{target_height}");
    } else {
        println!("[probe] FAIL：{RESIZE_TIMEOUT:?} 内没收到目标尺寸的帧");
    }
    std::process::exit(if changed { 0 } else { 1 });
}

/// 等一帧，返回帧本身；超时返回 `None`。
async fn wait_frame(
    connection: &RdpConnection,
    budget: Duration,
) -> Option<smartlink_core::remote::rdp::FrameUpdate> {
    let deadline = tokio::time::Instant::now() + budget;
    while tokio::time::Instant::now() < deadline {
        match connection.next_frame(POLL_INTERVAL).await {
            Ok(Some(frame)) => return Some(frame),
            Ok(None) => continue,
            Err(error) => {
                eprintln!("[probe] 收帧失败: {error}");
                return None;
            }
        }
    }
    None
}
