//! 屏幕 UDP 多 agent 并发投递压测（集成）。
//!
//! 验证 `ScreenUdpServer` 单任务主循环在多个 agent 同时推流时的吞吐与完整性：
//! 多个 agent 各自连续发送 P 帧，最后一帧的序号与载荷都必须抵达 `FrameSink`，
//! 即主循环没有因为发包等待或密钥查询而把某条流饿死。断言只走公开 API。

use std::future::Future;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use red_cell_common::screen::channel::ScreenChannel;
use smartlink_core::{FrameSink, ScreenSessionKeySource, ScreenUdpServer, ShutdownController};
use tokio::net::UdpSocket;

/// 同时推流的 agent 数量。
const AGENT_COUNT: u32 = 8;
/// 每个 agent 连续发送的帧数（序号 0..FRAMES_PER_AGENT）。
const FRAMES_PER_AGENT: u32 = 20;
/// 单帧载荷字节数，走紧凑 P 帧 FEC 档位。
const FRAME_PAYLOAD_BYTES: usize = 4096;
/// 载荷前 4 字节写入帧序号，便于区分不同帧。
const FRAME_INDEX_TAG_BYTES: usize = 4;
/// 32 字节会话密钥的填充种子；测试不追求随机性。
const SESSION_KEY_SEED: u8 = 0x37;
/// 会话密钥长度，必须与 `ScreenChannel::new` 要求一致。
const SESSION_KEY_LEN: usize = 32;
/// 首个 agent 编号，避免从 0 开始。
const FIRST_AGENT_ID: u32 = 0x5000_0001;
/// 等待全部帧被 `FrameSink` 消费的超时上限。
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
/// 轮询 `FrameSink` 快照的间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// 测试起点时刻（微秒），非零避免初值巧合。
const T0_US: u64 = 1_000_000;

/// 所有 agent 共用固定密钥的测试密钥源。
struct FixedKeys {
    key: Vec<u8>,
}

impl ScreenSessionKeySource for FixedKeys {
    fn session_key(&self, _agent_id: u32) -> impl Future<Output = Option<Vec<u8>>> + Send {
        let key = Some(self.key.clone());
        async move { key }
    }
}

/// 构造指定 agent / 帧号的帧载荷；内容可区分，末帧用于断言最终送达。
fn payload_for(agent_index: u32, frame_index: u32) -> Vec<u8> {
    let mut payload = vec![agent_index as u8; FRAME_PAYLOAD_BYTES];
    payload[..FRAME_INDEX_TAG_BYTES].copy_from_slice(&frame_index.to_be_bytes());
    payload
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_agent_p_frames_are_delivered_in_full() -> Result<(), Box<dyn std::error::Error>> {
    let key = vec![SESSION_KEY_SEED; SESSION_KEY_LEN];
    let shutdown = ShutdownController::new();
    let server = ScreenUdpServer::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        FixedKeys { key: key.clone() },
        shutdown.clone(),
    )
    .await?;
    let server_addr = server.local_addr()?;
    let server_task = tokio::spawn(server.run());

    let hub = FrameSink::global();
    let client = UdpSocket::bind("127.0.0.1:0").await?;

    let started = Instant::now();
    for agent_index in 0..AGENT_COUNT {
        let agent_id = FIRST_AGENT_ID + agent_index;
        hub.reset(agent_id);
        let mut channel = ScreenChannel::new(agent_id, &key, T0_US)?;
        for frame_index in 0..FRAMES_PER_AGENT {
            let payload = payload_for(agent_index, frame_index);
            channel.send_frame(&payload, false, T0_US + u64::from(frame_index))?;
            for datagram in channel.poll_outgoing() {
                client.send_to(&datagram, server_addr).await?;
            }
        }
    }

    let deadline = Instant::now() + DELIVERY_TIMEOUT;
    let mut delivered_all = false;
    while Instant::now() < deadline {
        let mut all_delivered = true;
        for agent_index in 0..AGENT_COUNT {
            let agent_id = FIRST_AGENT_ID + agent_index;
            let Some(frame) = hub.latest(agent_id) else {
                all_delivered = false;
                break;
            };
            if frame.frame_seq != FRAMES_PER_AGENT - 1
                || frame.payload != payload_for(agent_index, FRAMES_PER_AGENT - 1)
            {
                all_delivered = false;
                break;
            }
        }
        if all_delivered {
            delivered_all = true;
            break;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    let elapsed = started.elapsed();

    assert!(delivered_all, "多 agent 屏幕帧在 {DELIVERY_TIMEOUT:?} 内未全部送达");
    let total_frames = AGENT_COUNT * FRAMES_PER_AGENT;
    let frames_per_sec = f64::from(total_frames) / elapsed.as_secs_f64();
    eprintln!(
        "multi-agent screen udp: {AGENT_COUNT} agents x {FRAMES_PER_AGENT} frames \
         ({FRAME_PAYLOAD_BYTES} B) delivered in {elapsed:?} ({frames_per_sec:.0} frames/s aggregate)"
    );

    shutdown.initiate();
    server_task.await??;
    Ok(())
}
