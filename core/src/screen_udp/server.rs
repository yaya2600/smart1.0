//! 屏幕 UDP 服务端：监听绑定、单任务事件循环与套接字收发辅助。
//!
//! 承载 `ScreenUdpServer` 的构造与 `run` 主循环（遍历所有 agent 通道推进状态机、
//! 非阻塞发包、KCP tick 与密钥查询结果回填），以及发送/空闲回收/socket 缓冲配置等
//! 辅助函数。入站数据报解析与 KCP 派发细节见 `ingest.rs`。
//!
//! 本文件由 `screen_udp.rs` 拆分而来，模块内函数对父模块 `pub(super)` 可见。

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use red_cell_common::screen::transport::{
    SCREEN_TRANSPORT_MAX_WAIT_US, SCREEN_UDP_RECV_BUFFER_LEN, ScreenClock, next_wait_us, poll_cycle,
};
use red_cell_common::transport::kcp::KcpSession;
use socket2::{Domain, Protocol, Socket as Socket2, Type};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::ingest::{
    KCP_DISPATCH_QUEUE_CAPACITY, KCP_DISPATCH_SHUTDOWN_DRAIN, dispatch_kcp_worker,
    drain_kcp_to_queue, establish_entry, ingest_datagram,
};
use super::{
    AgentUdpEntry, KcpDataPlane, KeyLookupOutcome, PendingFirstDatagram,
    SCREEN_UDP_MAX_TRACKED_AGENTS, ScreenSessionKeySource, ScreenUdpClock,
    consume_operator_idr_request, handle_action,
};
use crate::frame_sink::{FrameSink, ScreenUdpMetrics};
use crate::screen_udp_kcp_dispatch::{KCP_CHAN_RTT_PROBE, encode_kcp_v2_channel_message};
use crate::screen_udp_kcp_lane::{KCP_LANE_TICK_US, now_ms};
use crate::shutdown::ShutdownController;

/// 通道空闲多久后释放，单位微秒（60 秒）。
///
/// 心跳间隔是 10 秒、判死阈值是 30 秒，再给 3 个心跳周期的余量：
/// 一个真正下线的 agent 一分钟后就会让出槽位，重新上线时重新建通道即可。
pub(super) const SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US: u64 = 60_000_000;

/// KCP RTT 静默探针发送周期，单位微秒（3 秒）。
///
/// 每 3 秒发 1 字节探针触发对端 KCP ACK，保证即使未开启键鼠控制也能实时显示 UDP 延迟。
const SCREEN_UDP_RTT_PROBE_INTERVAL_US: u64 = 3_000_000;

/// RTT 回写节流间隔（微秒，1 秒）：KCP srtt 每次 ACK 都可能变化，避免高频排队写注册表。
const SCREEN_UDP_RTT_SYNC_INTERVAL_US: u64 = 1_000_000;

/// RTT 同步队列容量（条）：单写者顺序落库，保证后到的观测值不会被旧任务覆盖。
const SCREEN_UDP_RTT_SYNC_QUEUE_CAPACITY: usize = 64;

/// 同步到 AgentRegistry 的 RTT 观测项：`(agent_id, Option<(毫秒, 来源)>)`。
type RttSyncUpdate = (u32, Option<(u32, &'static str)>);

/// 定期输出完整 ChannelStats 快照的间隔（微秒）。
///
/// M1 验收脚本靠这些快照计算真实 FEC/NACK/丢帧率；仅在 DEBUG 日志里查看
/// ChannelStats 会导致 release 日志缺指标，因此固定每 5 秒打一条 INFO。
const SCREEN_UDP_CHANNEL_STATS_LOG_INTERVAL_US: u64 = 5_000_000;

/// 屏幕 UDP 套接字目标内核收发缓冲大小（4 MiB）。
///
/// Windows 默认 UDP 缓冲约 64 KiB，60/90 fps 关键帧瞬间发出 100+ 分片时
/// 容易直接顶爆内核缓冲导致无谓丢包与重传；放大到 4 MiB 足以吸收多帧突发。
const SCREEN_UDP_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// 后台密钥查询结果队列容量，单位条。
///
/// 主循环每轮都会抽干这个队列；容量只需覆盖一小段突发。结果送出时用
/// `send().await`，队列满只会让后台查询任务稍等，不会丢密钥。
const SCREEN_UDP_KEY_LOOKUP_QUEUE_CAPACITY: usize = 64;

/// 屏幕流 UDP 服务。
pub struct ScreenUdpServer<S> {
    /// 所有 agent 共用的监听 socket。
    socket: UdpSocket,
    /// 会话密钥来源。
    keys: S,
    /// 优雅停机协调器。
    shutdown: ShutdownController,
    /// 测试可注入时钟；`None` 表示使用生产默认的 [`ScreenClock`]。
    clock: Option<Box<dyn ScreenUdpClock>>,
    /// KCP 通道消息的数据面；`None` 表示只跑屏幕 lane（单测默认）。
    data_plane: Option<KcpDataPlane>,
}

/// 判断一次 `recv_from` 失败是否属于可恢复的瞬时网络错误。
///
/// Windows 上向一个已经关闭的 UDP 端口发包后，内核会把回程 ICMP 端口不可达
/// 转成下一次 `recv_from` 的 `WSAECONNRESET (10054)`（Rust 映射为
/// [`io::ErrorKind::ConnectionReset`]）。这不代表本地 socket 损坏，只是「对端
/// 暂时没了」：agent 正常停流、重启或短暂掉线都会触发。若按致命错误处理，
/// 服务所有 agent 的整条 UDP 中继会永久退出，屏幕流只能退回 2590 TCP 回调，
/// 实测吞吐从数十 fps 掉到约 1 fps（2026-11 真机联测的周期性空窗即由此触发）。
///
/// 同类瞬时错误一并忽略：
/// - [`io::ErrorKind::ConnectionRefused`]：Linux 上 ICMP 端口不可达的等价映射；
/// - [`io::ErrorKind::ConnectionAborted`]：Windows 上部分 ICMP 错误的映射；
/// - [`io::ErrorKind::HostUnreachable`] / [`io::ErrorKind::NetworkUnreachable`]：
///   对端网络短暂不可达。
///
/// 其余错误（权限不足、参数非法等）仍然按致命处理：继续循环只会空转刷日志，
/// 交给 `main.rs` 的重启循环接手。
/// 为屏幕 UDP 套接字尽力放大内核收发缓冲（`SO_RCVBUF` / `SO_SNDBUF`）。
///
/// 操作系统可能按全局上限裁剪或拒绝（例如容器内受限于 `rmem_max`），
/// 因此失败只打警告不阻断监听启动。
fn configure_udp_socket_buffers(socket: &UdpSocket) {
    let sock_ref = socket2::SockRef::from(socket);
    if let Err(error) = sock_ref.set_recv_buffer_size(SCREEN_UDP_SOCKET_BUFFER_BYTES) {
        warn!(%error, target = SCREEN_UDP_SOCKET_BUFFER_BYTES, "screen udp SO_RCVBUF resize failed");
    }
    if let Err(error) = sock_ref.set_send_buffer_size(SCREEN_UDP_SOCKET_BUFFER_BYTES) {
        warn!(%error, target = SCREEN_UDP_SOCKET_BUFFER_BYTES, "screen udp SO_SNDBUF resize failed");
    }
    debug!(
        recv_buf = sock_ref.recv_buffer_size().unwrap_or(0),
        send_buf = sock_ref.send_buffer_size().unwrap_or(0),
        "screen udp socket kernel buffers configured"
    );
}

pub(super) fn is_recoverable_recv_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
    )
}

/// 创建 UDP 监听 socket；IPv6 通配地址显式关闭 V6ONLY 以同时接收 IPv4 映射包。
///
/// Windows 默认 `IPV6_V6ONLY=1`，不关掉时 `[::]:2601` 只接受 IPv6，旧 IPv4
/// agent 会全部连接不上；Linux 默认值虽为 0，显式设置保证跨平台一致。
fn bind_udp_socket(addr: SocketAddr) -> io::Result<UdpSocket> {
    let domain = if addr.is_ipv6() { Domain::IPV6 } else { Domain::IPV4 };
    let socket = Socket2::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if addr.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    let std_socket: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_socket)
}

impl<S: ScreenSessionKeySource> ScreenUdpServer<S> {
    /// 绑定 UDP 地址并构造服务。
    ///
    /// 只做 `bind`，不启动循环；调用方拿到实例后自行 `run().await`，
    /// 需要的话可以在 `bind` 之后读 `local_addr` 处理端口 0 的测试场景。
    ///
    /// 默认的双栈通配地址 `[::]:port` 在极少数禁用 IPv6 的系统上会绑定失败，
    /// 此时自动退回 `0.0.0.0:port`（同一端口），保证屏幕流仍可用。
    pub async fn bind(addr: SocketAddr, keys: S, shutdown: ShutdownController) -> io::Result<Self> {
        let socket = match bind_udp_socket(addr) {
            Ok(socket) => socket,
            Err(error) if addr.is_ipv6() && addr.ip().is_unspecified() => {
                let fallback = SocketAddr::from(([0, 0, 0, 0], addr.port()));
                warn!(%addr, %fallback, %error, "IPv6 屏幕 UDP 绑定失败，退回 IPv4 双栈兜底");
                bind_udp_socket(fallback)?
            }
            Err(error) => return Err(error),
        };
        configure_udp_socket_buffers(&socket);
        Ok(Self { socket, keys, shutdown, clock: None, data_plane: None })
    }

    /// 绑定 UDP 地址并挂上 KCP 数据面；生产启动走这里。
    ///
    /// 数据面只在收到 KCP 完整消息时才被读取，绑定阶段不触碰事件总线，
    /// 因此与 [`Self::bind`] 一样可以安全重试。
    pub async fn bind_with_data_plane(
        addr: SocketAddr,
        keys: S,
        shutdown: ShutdownController,
        data_plane: KcpDataPlane,
    ) -> io::Result<Self> {
        let mut server = Self::bind(addr, keys, shutdown).await?;
        server.data_plane = Some(data_plane);
        Ok(server)
    }

    /// 绑定 UDP 地址并注入测试时钟；生产代码请使用 [`Self::bind`]。
    ///
    /// 只有集成测试会调用这里：把时钟换成可手动推进的实现后，保活判死、
    /// 空闲槽位回收等依赖时间的行为可以在毫秒级验证。除时钟来源外，
    /// 与 [`Self::bind`] 完全等价。
    #[doc(hidden)]
    pub async fn bind_with_clock(
        addr: SocketAddr,
        keys: S,
        shutdown: ShutdownController,
        clock: Box<dyn ScreenUdpClock>,
    ) -> io::Result<Self> {
        let mut server = Self::bind(addr, keys, shutdown).await?;
        server.clock = Some(clock);
        Ok(server)
    }

    /// 返回实际绑定的本地地址（只读，不触碰协议逻辑）。
    ///
    /// 调用方在端口配 0 时靠这里拿到系统分配的真实端口，再回写端点公告；
    /// 绑定后立即读取 socket，不需要等 `run()` 启动。
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// 进入事件循环，直到停机通知到达或 socket 出现不可恢复错误。
    pub async fn run(self) -> io::Result<()>
    where
        S: 'static,
    {
        let Self { socket, keys, shutdown, clock, data_plane } = self;
        // 生产路径没有注入时钟，这里回落到基于 `Instant` 的默认实现。
        let clock: Box<dyn ScreenUdpClock> = clock.unwrap_or_else(|| Box::new(ScreenClock::new()));
        let hub = FrameSink::global();
        let downlink_notify = hub.downlink_notifier();
        let mut entries: HashMap<u32, AgentUdpEntry> = HashMap::new();
        // 收包缓冲复用一块定长数组：单个数据报上限 1218 字节，2048 足够。
        let mut buffer = [0u8; SCREEN_UDP_RECV_BUFFER_LEN];
        // 密钥查询可能触发数据库 I/O，必须交给后台任务：主循环持有全部 agent
        // 的通道状态，一旦在循环里 await 查询，所有流都会一起停顿。
        let keys = Arc::new(keys);
        // 正在后台查密钥的 agent → 暂存的首个数据报；查回后在主循环里建通道。
        let mut pending_lookups: HashMap<u32, PendingFirstDatagram> = HashMap::new();
        let (key_ready_tx, mut key_ready_rx) =
            mpsc::channel::<KeyLookupOutcome>(SCREEN_UDP_KEY_LOOKUP_QUEUE_CAPACITY);

        // KCP 完整消息交给单写者 worker 串行派发；没有数据面（纯屏幕测试）
        // 时不建队列，`handle_kcp_datagram` 按「队列不可用」记日志丢弃。
        let (kcp_tx, kcp_worker) = match data_plane.as_ref() {
            Some(plane) => {
                let (sender, receiver) = mpsc::channel(KCP_DISPATCH_QUEUE_CAPACITY);
                let worker = tokio::spawn(dispatch_kcp_worker(plane.clone(), receiver));
                (Some(sender), Some(worker))
            }
            None => (None, None),
        };
        // KCP RTT 回写走单写者队列：顺序固定且不阻塞 UDP 主循环。
        let rtt_sync = data_plane.as_ref().map(|plane| {
            let (sender, mut receiver) =
                mpsc::channel::<RttSyncUpdate>(SCREEN_UDP_RTT_SYNC_QUEUE_CAPACITY);
            let registry = plane.registry.clone();
            let worker = tokio::spawn(async move {
                while let Some((agent_id, observed)) = receiver.recv().await {
                    registry.set_rtt_ms(agent_id, observed).await;
                }
            });
            (sender, worker)
        });

        match socket.local_addr() {
            Ok(local) => info!(%local, "screen udp server listening"),
            Err(error) => warn!(%error, "screen udp server bound but local_addr unavailable"),
        }

        // 记录致命退出错误，确保错误分支同样走到尾部的 worker drain 逻辑（P2-4）。
        let mut exit_error: Option<io::Error> = None;

        loop {
            // 停机优先：避免关闭过程里还去处理新包。
            if shutdown.is_shutting_down() {
                info!("screen udp server stopping: shutdown already initiated");
                break;
            }

            let now_us = clock.now_us();

            // 先释放空闲通道，再推进状态机，保证本轮 `next_wait_us` 不包含死连接。
            prune_idle_entries(&mut entries, hub, now_us);

            // 每拍推进所有通道：先 poll（产 NACK / 心跳 / 超时事件），
            // 再发发件箱，处理事件与操作员请求——两者都可能再生成待发包
            // （IDR），最后统一抽干发件箱。
            for entry in entries.values_mut() {
                let agent_id = entry.channel.agent_id();
                let cycle = poll_cycle(&mut entry.channel, now_us);
                send_datagrams(&socket, entry.peer, agent_id, &cycle.outgoing);
                for action in cycle.actions {
                    handle_action(entry, action, hub, now_us);
                }
                // 操作员请求排在自动事件之后、最后一次 poll_outgoing 之前：
                // 这样同一拍就能把新入队的 IDR 数据报发出去。
                // 返回值只表示本拍是否新入队了一个 IDR 数据报，循环里不做分支；
                let _idr_queued = consume_operator_idr_request(entry, hub, now_us);
                let outgoing = entry.channel.poll_outgoing();
                send_datagrams(&socket, entry.peer, agent_id, &outgoing);

                // 下行实时消息（例如 2600 键鼠输入）：按需懒建 KCP 会话并立刻发出，
                // 不再等待 agent 300ms HTTP 轮询。
                let downlinks = hub.take_kcp_downlinks(agent_id);
                if !downlinks.is_empty() {
                    let session = entry.kcp.get_or_insert_with(|| {
                        KcpSession::from_session_id(agent_id, &entry.session_key)
                    });
                    let kcp_now = now_ms(now_us);
                    for msg in downlinks {
                        let framed = encode_kcp_v2_channel_message(
                            msg.channel,
                            msg.request_id,
                            &msg.payload,
                        );
                        let _ = session.send(&framed, kcp_now);
                    }
                }

                // 定期发 1 字节静默探针维护实时 RTT 采样（仅在有活跃屏幕通道时）。
                if entry.last_rtt_probe_us == 0
                    || now_us.saturating_sub(entry.last_rtt_probe_us)
                        >= SCREEN_UDP_RTT_PROBE_INTERVAL_US
                {
                    let session = entry.kcp.get_or_insert_with(|| {
                        KcpSession::from_session_id(agent_id, &entry.session_key)
                    });
                    let framed = encode_kcp_v2_channel_message(KCP_CHAN_RTT_PROBE, 0, &[0u8]);
                    let _ = session.send(&framed, now_ms(now_us));
                    entry.last_rtt_probe_us = now_us;
                }

                // KCP lane：先在队列有空位时继续抽干此前受背压暂存的消息，再把
                // 入站回包与 tick 产出合起来发出去。
                if entry.kcp.is_some() {
                    let kcp_now = now_ms(now_us);
                    let mut kcp_outgoing = std::mem::take(&mut entry.kcp_outbox);
                    let mut dead_link = false;
                    if let Some(session) = entry.kcp.as_mut() {
                        drain_kcp_to_queue(agent_id, session, kcp_tx.as_ref());
                        kcp_outgoing.extend(session.tick(kcp_now));
                        dead_link = session.is_dead_link(kcp_now);
                    }
                    send_datagrams(&socket, entry.peer, agent_id, &kcp_outgoing);
                    if dead_link {
                        // 队头段超时到上限仍未确认：对端换了地址或已不收这条
                        // 流。丢掉会话，等下一个 KCP 段重新建立。
                        warn!(%agent_id, "kcp lane link dead; session dropped");
                        entry.kcp = None;
                        entry.kcp_outbox.clear();
                    }
                }

                // 同步通道遥测快照到 FrameSink，供前端底栏展示实时 RTT 与传输状态。
                let ch_stats = entry.channel.stats();
                if now_us.saturating_sub(entry.last_stats_log_us)
                    >= SCREEN_UDP_CHANNEL_STATS_LOG_INTERVAL_US
                {
                    entry.last_stats_log_us = now_us;
                    info!(
                        %agent_id,
                        datagrams_sent = ch_stats.datagrams_sent,
                        datagrams_received = ch_stats.datagrams_received,
                        datagrams_rejected = ch_stats.datagrams_rejected,
                        frames_sent = ch_stats.frames_sent,
                        frames_delivered = ch_stats.frames_delivered,
                        frames_dropped = ch_stats.frames_dropped,
                        fec_recoveries = ch_stats.fec_recoveries,
                        nacks_sent = ch_stats.nacks_sent,
                        retransmits_sent = ch_stats.retransmits_sent,
                        idr_requests_received = ch_stats.idr_requests_received,
                        idr_requests_sent = ch_stats.idr_requests_sent,
                        "screen udp channel stats"
                    );
                }
                let rtt_ms = entry.kcp.as_ref().map(KcpSession::srtt_ms).filter(|&ms| ms > 0);
                // KCP RTT 变化时节流投递到单写者队列，屏幕流关闭后总览仍可显示最近一次链路延迟。
                let sync_due = entry.last_rtt_sync_us == 0
                    || rtt_ms.is_none()
                    || now_us.saturating_sub(entry.last_rtt_sync_us)
                        >= SCREEN_UDP_RTT_SYNC_INTERVAL_US;
                if entry.last_registered_rtt != rtt_ms
                    && sync_due
                    && let Some((rtt_tx, _)) = rtt_sync.as_ref()
                    && rtt_tx.try_send((agent_id, rtt_ms.map(|ms| (ms, "kcp")))).is_ok()
                {
                    entry.last_registered_rtt = rtt_ms;
                    entry.last_rtt_sync_us = now_us;
                }
                hub.set_udp_metrics(
                    agent_id,
                    ScreenUdpMetrics {
                        udp_active: true,
                        rtt_ms,
                        frames_dropped: ch_stats.frames_dropped,
                        fec_recoveries: ch_stats.fec_recoveries,
                        nacks_sent: ch_stats.nacks_sent,
                        // 传 0 保留已上报的显示器总数与当前屏下标，不被定时遥测刷回默认 1/0。
                        monitor_count: 0,
                        active_monitor: 0,
                    },
                );
            }

            let wait_us = entries
                .values()
                .map(|entry| next_wait_us(&entry.channel, now_us))
                .min()
                .unwrap_or(SCREEN_TRANSPORT_MAX_WAIT_US);
            // 只要还有 KCP 会话，睡眠上限就压到 KCP tick：屏幕 lane 空闲时
            // 一次睡满 1 秒，重传会拖到下一秒才被推出去。
            let wait_us = if entries.values().any(|entry| entry.kcp.is_some()) {
                wait_us.min(KCP_LANE_TICK_US)
            } else {
                wait_us
            };

            tokio::select! {
                // 停机分支放最前：`biased` 保证它每轮都被优先检查。
                biased;
                () = shutdown.notified() => {
                    info!("screen udp server reached shutdown; stopping");
                    break;
                }
                () = downlink_notify.notified() => {
                    // 下行实时消息（如 2600 键鼠输入）入队，立刻回到循环顶部发包，压低延迟。
                }
                Some((agent_id, key)) = key_ready_rx.recv() => {
                    // 后台密钥查询返回：用暂存的首包补建通道，主循环始终不等待查询。
                    if let Some(pending) = pending_lookups.remove(&agent_id)
                        && let Some(session_key) = key
                    {
                        if entries.len() >= SCREEN_UDP_MAX_TRACKED_AGENTS {
                            warn!(
                                %agent_id,
                                max = SCREEN_UDP_MAX_TRACKED_AGENTS,
                                "screen udp agent table full; deferred datagram dropped"
                            );
                        } else if !entries.contains_key(&agent_id) {
                            establish_entry(
                                &mut entries,
                                hub,
                                agent_id,
                                session_key,
                                &pending.datagram,
                                pending.peer,
                                pending.arrived_us,
                            );
                        }
                    }
                }
                received = socket.recv_from(&mut buffer) => {
                    match received {
                        Ok((len, peer)) => {
                            // 收包后重新取时刻：`now_us` 上面那份可能已经过期。
                            let now_us = clock.now_us();
                            ingest_datagram(
                                &mut entries,
                                &keys,
                                hub,
                                kcp_tx.as_ref(),
                                &mut pending_lookups,
                                &key_ready_tx,
                                &buffer[..len],
                                peer,
                                now_us,
                            )
                            .await;
                            // 顺手抽干内核接收缓冲里同一帧其余分片，把单帧重组收进同一次唤醒。
                            for _ in 1..SCREEN_UDP_RECV_BATCH_MAX {
                                match socket.try_recv_from(&mut buffer) {
                                    Ok((extra_len, extra_peer)) => {
                                        let batch_now_us = clock.now_us();
                                        ingest_datagram(
                                            &mut entries,
                                            &keys,
                                            hub,
                                            kcp_tx.as_ref(),
                                            &mut pending_lookups,
                                            &key_ready_tx,
                                            &buffer[..extra_len],
                                            extra_peer,
                                            batch_now_us,
                                        )
                                        .await;
                                    }
                                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                        break;
                                    }
                                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                                        continue;
                                    }
                                    Err(error) if is_recoverable_recv_error(&error) => {
                                        debug!(
                                            %error,
                                            "screen udp batch recv transient error; continuing"
                                        );
                                        break;
                                    }
                                    Err(error) => {
                                        exit_error = Some(error);
                                        break;
                                    }
                                }
                            }
                            if exit_error.is_some() {
                                break;
                            }
                        }
                        // 信号打断不是错误，回到循环顶部继续。
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        // 对端关停或网络抖动带来的瞬时错误只丢弃这一拍：让整条
                        // UDP 中继退出会把所有 agent 永久压回慢速 TCP 回调。
                        Err(error) if is_recoverable_recv_error(&error) => {
                            debug!(%error, "screen udp recv transient error; continuing");
                        }
                        Err(error) => {
                            exit_error = Some(error);
                            break;
                        }
                    }
                }
                () = tokio::time::sleep(Duration::from_micros(wait_us)) => {}
            }
        }

        // 无论正常停机还是致命错误退出，都先关队列入口，再给 worker 一点时间把残余消息派发完；
        // 超时就放弃残留：进程正在收尾，回执靠 agent 重传（P2-4）。
        drop(kcp_tx);
        if let Some(mut worker) = kcp_worker
            && tokio::time::timeout(KCP_DISPATCH_SHUTDOWN_DRAIN, &mut worker).await.is_err()
        {
            warn!("kcp dispatch worker did not drain before shutdown timeout; aborting");
            worker.abort();
        }
        if let Some((rtt_tx, rtt_worker)) = rtt_sync {
            drop(rtt_tx);
            let _ = tokio::time::timeout(KCP_DISPATCH_SHUTDOWN_DRAIN, rtt_worker).await;
        }
        match exit_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// 把一批数据报依次发给同一个对端，不等待发送缓冲区腾空。
///
/// 内核发送缓冲满（`WouldBlock`）时直接丢弃该数据报：UDP 本身不保证送达，
/// 丢包由通道的 NACK / IDR 机制兜底；若在这里 await 发送完成，单个写满发送
/// 缓冲的 agent 会把整条主循环（所有 agent 的收包与 tick）一起拖住。
fn send_datagrams(socket: &UdpSocket, peer: SocketAddr, agent_id: u32, datagrams: &[Vec<u8>]) {
    for datagram in datagrams {
        match socket.try_send_to(datagram, peer) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                debug!(%agent_id, %peer, "screen udp send buffer full; datagram dropped");
            }
            Err(error) => {
                warn!(%agent_id, %peer, %error, "screen udp send failed");
            }
        }
    }
}

/// 释放 `SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US` 内没有任何来包的通道。
pub(super) fn prune_idle_entries(
    entries: &mut HashMap<u32, AgentUdpEntry>,
    hub: &FrameSink,
    now_us: u64,
) {
    let expired: Vec<u32> = entries
        .iter()
        .filter(|(_, entry)| {
            now_us.saturating_sub(entry.last_seen_us) >= SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US
        })
        .map(|(agent_id, _)| *agent_id)
        .collect();

    for agent_id in expired {
        entries.remove(&agent_id);
        // 同步清掉 hub 里的帧序号与 UDP 活跃状态，避免该 agent 重新上线时
        // 新流的 `frame_seq` 被旧的高水位判成陈旧帧。
        hub.clear_udp_active(agent_id);
        hub.forget_agent(agent_id);
        info!(agent_id, "screen udp session released after idle timeout");
    }
}

/// 单次事件循环唤醒后批量抽干的 UDP 数据报上限。
///
/// 60 fps 下单帧 P 帧约 13 片、I 帧约 125 片；每次 `recv_from` 唤醒后顺手用
/// `try_recv_from` 最多连收 64 片，避免每片都重跑 `poll_cycle` 与 `tokio::select!` 定时器分配，
/// 同时把单次批处理控制在几十微秒内不饿死停机与定时任务。
const SCREEN_UDP_RECV_BATCH_MAX: usize = 64;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::net::UdpSocket as StdUdpSocket;

    /// 默认通配 IPv6 绑定必须同时收到 IPv4 映射包与 IPv6 包。
    #[tokio::test]
    async fn dual_stack_bind_receives_ipv4_and_ipv6() {
        let socket = bind_udp_socket("[::]:0".parse().unwrap()).expect("dual-stack bind");
        let port = socket.local_addr().unwrap().port();

        let v4 = StdUdpSocket::bind("127.0.0.1:0").expect("bind v4 client");
        v4.send_to(b"v4", ("127.0.0.1", port)).expect("send v4");
        let mut buf = [0u8; 8];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf))
            .await
            .expect("recv v4 timeout")
            .expect("recv v4");
        assert_eq!(&buf[..n], b"v4");

        // 部分 CI/容器可能禁用 IPv6 loopback；可用时才验证。
        if let Ok(v6) = StdUdpSocket::bind("[::1]:0") {
            v6.send_to(b"v6", ("::1", port)).expect("send v6");
            let (n, _) = tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf))
                .await
                .expect("recv v6 timeout")
                .expect("recv v6");
            assert_eq!(&buf[..n], b"v6");
        }
    }
}
