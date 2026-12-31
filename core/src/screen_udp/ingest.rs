//! 屏幕 UDP 的入站数据报路由与 KCP 数据面处理。
//!
//! 负责按 KCP / 屏幕 lane 分流数据报、首次出现的 agent 后台查密钥与首包回放、
//! 通道条目建立、KCP 可靠流会话推进（入站段 → 派发队列；出站背压抽干），以及
//! 单写者 KCP 派发 worker。主循环 `ScreenUdpServer::run` 只调用这里的入口。
//!
//! 本文件由 `screen_udp.rs` 拆分而来，模块内函数对父模块 `pub(super)` 可见。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use red_cell_common::screen::channel::ScreenChannel;
use red_cell_common::screen::udp_header::ScreenUdpHeader;
use red_cell_common::transport::kcp::{KcpSession, parse_kcp_agent_id};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::{
    AgentUdpEntry, KcpDataPlane, KeyLookupOutcome, PendingFirstDatagram,
    SCREEN_UDP_MAX_TRACKED_AGENTS, ScreenSessionKeySource, handle_action,
};
use crate::frame_sink::{FrameSink, ScreenUdpMetrics};
use crate::screen_udp_kcp_lane::{now_ms, try_take_kcp};
/// 一条待派发的 KCP 完整消息：`agent_id` + 重组后的原始消息体。
pub(super) type KcpDispatchItem = (u32, Vec<u8>);

/// KCP 派发队列容量。
///
/// 队列只吸收「一道数据报里重组出的多条消息」这种突发；1024 条远大于单包
/// 可能携带的消息数。队列满时丢新消息：回执丢了下一次传输会重来，主循环
/// 不能为了等一次落库停摆。
pub(super) const KCP_DISPATCH_QUEUE_CAPACITY: usize = 1024;

/// 停机时等待派发队列排空的上限。
pub(super) const KCP_DISPATCH_SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

/// 单写者消费 KCP 派发队列。
///
/// 必须只有一个消费者，且串行 `await` 每条派发：同一 agent 的下载 chunk 与
/// close 回调在队列里保持到达顺序，换成 `tokio::spawn` 会打乱写入次序。
pub(super) async fn dispatch_kcp_worker(
    plane: KcpDataPlane,
    mut receiver: mpsc::Receiver<KcpDispatchItem>,
) {
    while let Some((agent_id, message)) = receiver.recv().await {
        crate::screen_udp_kcp_dispatch::dispatch_kcp_message(Some(&plane), agent_id, &message)
            .await;
    }
    debug!("kcp dispatch worker stopped: queue closed");
}

/// 主循环处理一个入站数据报的统一入口。
///
/// 首次出现的 agent 不在主循环里同步等密钥：交给后台任务查询，首包暂存，
/// 查回后由 `key_ready_rx` 分支补建通道；其余数据报直接进入常规处理路径。
#[allow(clippy::too_many_arguments)]
pub(super) async fn ingest_datagram<S: ScreenSessionKeySource + 'static>(
    entries: &mut HashMap<u32, AgentUdpEntry>,
    keys: &Arc<S>,
    hub: &FrameSink,
    kcp_tx: Option<&mpsc::Sender<KcpDispatchItem>>,
    pending_lookups: &mut HashMap<u32, PendingFirstDatagram>,
    key_ready_tx: &mpsc::Sender<KeyLookupOutcome>,
    datagram: &[u8],
    peer: SocketAddr,
    now_us: u64,
) {
    if defer_unknown_agent_datagram(
        entries,
        pending_lookups,
        keys,
        key_ready_tx,
        datagram,
        peer,
        now_us,
    ) {
        return;
    }
    // `&Arc<S>` 经 Deref 直接拿到 `&S`，不必克隆。
    let source: &S = keys;
    handle_datagram(entries, source, hub, kcp_tx, datagram, peer, now_us).await;
}

/// 首次出现的 agent：发起后台密钥查询并暂存首个数据报，返回 `true` 表示已接管。
///
/// 返回 `false` 时数据报交回 `handle_datagram` 按原路径处理（KCP 段、已有通道、
/// 表满、非法包头都不在这里拦）。后台查询期间该 agent 的后续数据报直接丢弃，
/// 避免无界缓存；通道建立后缺失的分片由 NACK / IDR 补齐。
pub(super) fn defer_unknown_agent_datagram<S: ScreenSessionKeySource + 'static>(
    entries: &HashMap<u32, AgentUdpEntry>,
    pending_lookups: &mut HashMap<u32, PendingFirstDatagram>,
    keys: &Arc<S>,
    key_ready_tx: &mpsc::Sender<KeyLookupOutcome>,
    datagram: &[u8],
    peer: SocketAddr,
    now_us: u64,
) -> bool {
    // KCP lane 由 `handle_kcp_datagram` 按明文 agent_id 独立建链，不走屏幕首包查询。
    if try_take_kcp(datagram).is_some() {
        return false;
    }
    let Ok((header, _)) = ScreenUdpHeader::parse(datagram) else {
        return false;
    };
    let agent_id = header.agent_id;
    if entries.contains_key(&agent_id) || entries.len() >= SCREEN_UDP_MAX_TRACKED_AGENTS {
        return false;
    }
    if pending_lookups.contains_key(&agent_id) {
        // 后台查询尚未返回：首个数据报已经暂存，重复分片不再堆积。
        return true;
    }
    if pending_lookups.len() >= SCREEN_UDP_MAX_TRACKED_AGENTS {
        // 在途查询已满：直接丢弃，不退回到主循环同步等密钥的旧路径。
        debug!(%agent_id, %peer, "screen udp pending key lookup table full; datagram dropped");
        return true;
    }

    let sender = key_ready_tx.clone();
    let keys = Arc::clone(keys);
    // 后台任务只查密钥、不碰主循环状态；结果经 channel 交回主循环处理。
    tokio::spawn(async move {
        // 主循环退出 / 停机后结果接收端被释放，`closed()` 立即就绪并取消密钥查询，
        // 避免数据库查询挂起时任务无限游离。
        let key = tokio::select! {
            biased;
            () = sender.closed() => return,
            key = keys.session_key(agent_id) => key,
        };
        let _ = sender.send((agent_id, key)).await;
    });
    pending_lookups.insert(
        agent_id,
        PendingFirstDatagram { datagram: datagram.to_vec(), peer, arrived_us: now_us },
    );
    true
}

/// 用已取到的会话密钥新建通道条目，并把触发建通道的数据报喂给状态机。
///
/// 调用方必须保证 `entries` 里尚无该 agent 的条目且未超跟踪上限。
pub(super) fn establish_entry(
    entries: &mut HashMap<u32, AgentUdpEntry>,
    hub: &FrameSink,
    agent_id: u32,
    session_key: Vec<u8>,
    datagram: &[u8],
    peer: SocketAddr,
    now_us: u64,
) {
    let mut entry = match ScreenChannel::new(agent_id, &session_key, now_us) {
        Ok(channel) => AgentUdpEntry {
            channel,
            peer,
            last_seen_us: now_us,
            idr_attempts: 0,
            idr_backoff_until_us: 0,
            session_key,
            last_rtt_probe_us: 0,
            last_registered_rtt: None,
            last_rtt_sync_us: 0,
            last_stats_log_us: now_us,
            screen_lane_seen: true,
            kcp: None,
            kcp_outbox: Vec::new(),
        },
        Err(error) => {
            warn!(%agent_id, %peer, %error, "screen udp channel creation failed");
            return;
        }
    };

    info!(%agent_id, %peer, "screen udp channel established");
    // 新流从 `frame_seq = 0` 开始，hub 侧必须丢掉上一轮的高水位记录，并立刻标记 UDP 活跃。
    hub.reset(agent_id);
    hub.set_udp_metrics(
        agent_id,
        ScreenUdpMetrics { udp_active: true, ..ScreenUdpMetrics::default() },
    );

    let actions = entry.channel.on_datagram(datagram, now_us);
    for action in actions {
        handle_action(&mut entry, action, hub, now_us);
    }
    entries.insert(agent_id, entry);
}

/// 处理一个入站数据报：解析包头 → 找到/新建通道 → 派发事件。
///
/// 检查顺序固定为「解析 → 已有通道 → 表满 → 取密钥」：表满时不去打数据库，
/// 避免攻击者用随机 agent_id 放大查询。
///
/// 生产主循环的新 agent 走 [`ingest_datagram`] 的后台查询路径，不会走到这里
/// 的密钥 await；保留此分支供单测与直接调用方使用。
pub(super) async fn handle_datagram<S: ScreenSessionKeySource>(
    entries: &mut HashMap<u32, AgentUdpEntry>,
    keys: &S,
    hub: &FrameSink,
    kcp_tx: Option<&mpsc::Sender<KcpDispatchItem>>,
    datagram: &[u8],
    peer: SocketAddr,
    now_us: u64,
) {
    // KCP lane 排在屏幕头解析之前：它有自己的 24 字节段头，套屏幕头解析必然
    // 失败。判别式同时要求「首字节是 KCP 标识」和「剩余字节能解出一个合法
    // 段」，所以屏幕 IdrRequest（同样以 0x02 开头）不会被吞。
    if let Some(packet) = try_take_kcp(datagram) {
        handle_kcp_datagram(entries, keys, hub, kcp_tx, packet, peer, now_us).await;
        return;
    }

    // 包头是明文（`agent_id` / 分片信息必须在解密前就能读到），
    // 解析失败说明包本身不合法，直接丢。
    let (header, _payload) = match ScreenUdpHeader::parse(datagram) {
        Ok(parsed) => parsed,
        Err(error) => {
            debug!(%peer, %error, "screen udp datagram rejected at header parse");
            return;
        }
    };
    let agent_id = header.agent_id;

    if let Some(entry) = entries.get_mut(&agent_id) {
        // 公网环境下源端口可能变化（NAT 重绑定），以最新地址为准。
        entry.peer = peer;
        entry.last_seen_us = now_us;
        if !entry.screen_lane_seen {
            entry.screen_lane_seen = true;
            info!(%agent_id, %peer, "screen udp channel established");
        }
        let actions = entry.channel.on_datagram(datagram, now_us);
        for action in actions {
            handle_action(entry, action, hub, now_us);
        }
        return;
    }

    if entries.len() >= SCREEN_UDP_MAX_TRACKED_AGENTS {
        warn!(
            %agent_id,
            %peer,
            max = SCREEN_UDP_MAX_TRACKED_AGENTS,
            "screen udp agent table full; datagram dropped"
        );
        return;
    }

    let Some(session_key) = keys.session_key(agent_id).await else {
        debug!(%agent_id, %peer, "screen udp session key unavailable; datagram dropped");
        return;
    };

    establish_entry(entries, hub, agent_id, session_key, datagram, peer, now_us);
}

/// 处理一个 KCP lane 数据报。
///
/// Native Wire v3 把 `agent_id` 明文放在 KCP lane 头里，因此无需先等到屏幕
/// lane 建链：第一个 KCP 数据报即可按 `agent_id` 取会话密钥并冷启动条目。
async fn handle_kcp_datagram<S: ScreenSessionKeySource>(
    entries: &mut HashMap<u32, AgentUdpEntry>,
    keys: &S,
    hub: &FrameSink,
    kcp_tx: Option<&mpsc::Sender<KcpDispatchItem>>,
    packet: &[u8],
    peer: SocketAddr,
    now_us: u64,
) {
    let Some(agent_id) = parse_kcp_agent_id(packet) else {
        debug!(%peer, "kcp lane datagram missing agent_id; dropped");
        return;
    };

    if !entries.contains_key(&agent_id) {
        if entries.len() >= SCREEN_UDP_MAX_TRACKED_AGENTS {
            warn!(
                %agent_id,
                %peer,
                max = SCREEN_UDP_MAX_TRACKED_AGENTS,
                "screen udp agent table full; kcp lane datagram dropped"
            );
            return;
        }
        let Some(session_key) = keys.session_key(agent_id).await else {
            debug!(%agent_id, %peer, "kcp lane session key unavailable; datagram dropped");
            return;
        };
        let channel = match ScreenChannel::new(agent_id, &session_key, now_us) {
            Ok(channel) => channel,
            Err(error) => {
                warn!(%agent_id, %peer, %error, "kcp lane cold-start channel failed");
                return;
            }
        };
        hub.reset(agent_id);
        hub.set_udp_metrics(
            agent_id,
            ScreenUdpMetrics { udp_active: true, ..ScreenUdpMetrics::default() },
        );
        info!(%agent_id, %peer, "kcp lane cold-start entry established without screen datagram");
        entries.insert(
            agent_id,
            AgentUdpEntry {
                channel,
                peer,
                last_seen_us: now_us,
                idr_attempts: 0,
                idr_backoff_until_us: 0,
                session_key,
                last_rtt_probe_us: 0,
                last_registered_rtt: None,
                last_rtt_sync_us: 0,
                last_stats_log_us: now_us,
                screen_lane_seen: false,
                kcp: None,
                kcp_outbox: Vec::new(),
            },
        );
    }

    let entry = match entries.get_mut(&agent_id) {
        Some(entry) => entry,
        None => return,
    };
    if entry.kcp.is_none() {
        let key = if entry.session_key.is_empty() {
            let Some(key) = keys.session_key(agent_id).await else {
                debug!(%agent_id, %peer, "kcp lane session key unavailable; datagram dropped");
                return;
            };
            key
        } else {
            entry.session_key.clone()
        };
        let session = KcpSession::from_session_id(agent_id, &key);
        info!(%agent_id, %peer, conv = session.conv(), "kcp lane session established");
        entry.kcp = Some(session);
    }

    // NAT 重绑定后源地址会变：以最新地址为准，回包也发回这里。
    entry.peer = peer;
    // KCP 包同样算该 agent 活着：纯文件传输期间屏幕通道没包也不会被回收。
    entry.last_seen_us = now_us;
    if let Some(session) = entry.kcp.as_mut() {
        let replies = session.on_datagram(packet, now_ms(now_us));
        entry.kcp_outbox.extend(replies);
        drain_kcp_to_queue(agent_id, session, kcp_tx);
    }
}

/// 在派发队列有空位时把 KCP 已重组好的完整消息送入单写者 worker 队列（C3）。
///
/// - 队列满（`capacity() == 0`）时立即停手，消息保留在 `KcpSession` 接收队列中，
///   由 KCP 窗口通告向对端施加自然背压，待 worker 消费释放空位后在下一拍继续抽出；
/// - 未配置数据面（`kcp_tx` 为 `None`）时仅在实际有消息被丢弃时记一条告警，避免空告警刷屏。
pub(super) fn drain_kcp_to_queue(
    agent_id: u32,
    session: &mut KcpSession,
    kcp_tx: Option<&mpsc::Sender<KcpDispatchItem>>,
) {
    let Some(sender) = kcp_tx else {
        let mut dropped = 0usize;
        while session.recv().is_some() {
            dropped += 1;
        }
        if dropped > 0 {
            warn!(%agent_id, count = dropped, "kcp dispatch queue unavailable; messages dropped");
        }
        return;
    };
    while sender.capacity() > 0 {
        let Some(message) = session.recv() else {
            break;
        };
        if let Err(error) = sender.try_send((agent_id, message)) {
            match error {
                mpsc::error::TrySendError::Full((agent_id, message)) => {
                    warn!(%agent_id, bytes = message.len(), "kcp dispatch queue full; message dropped");
                }
                mpsc::error::TrySendError::Closed((agent_id, message)) => {
                    warn!(%agent_id, bytes = message.len(), "kcp dispatch queue closed; message dropped");
                }
            }
            break;
        }
    }
}
