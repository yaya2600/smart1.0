//! SmartLink 屏幕 UDP 发端（Specter / Windows）。
//!
//! 职责边界：
//! - [`crate::screen::stream`] 只负责把桌面采集成 `ScreenFrame`；
//! - [`super::screen_bridge`] 决定「什么时候推」；
//! - 本模块负责「怎么推」：把裸帧载荷交给 [`ScreenChannel`] 分片、加密、
//!   排队，再用 UDP 发出去，同时回收 NACK / 关键帧请求 / 保活计时等事件。
//!
//! 为什么用 `std::net::UdpSocket` 而不是 tokio 的 UDP：Specter 主循环跑在
//! `current_thread` 运行时上，整个 agent 只有一个线程。推流期间每拍（约
//! 一个帧间隔）调用一次 [`ScreenUdpTransport::pump`]，把 socket 设为非阻塞后内联
//! drain 即可，不需要额外任务，也就不需要 `tokio::spawn`（在 current_thread
//! 上反而会引出「后台任务永远排不上」的假死）。
//!
//! 关键纪律：本模块**永不**调用 [`ScreenChannel::reset`]。发端一旦把帧序号
//! 打回 0，AES-256-CTR 的 nonce 就会和上一轮重合，等价于把明文直接送上网。
//! 对端判死也只能保持会话、记日志、等回调通道恢复。

use std::io::ErrorKind;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::{Arc, Mutex};

use red_cell_common::screen::channel::{ChannelAction, ChannelStats, ScreenChannel};
use red_cell_common::screen::transport::{SCREEN_UDP_RECV_BUFFER_LEN, ScreenClock};
use red_cell_common::transport::kcp::{KCP_TICK_INTERVAL_MS, KcpSession};
use tracing::{debug, info, warn};

use crate::bof_transport::SendOutcome;
use crate::config::SpecterConfig;

/// 屏幕 UDP 监听端口缺省值，与 teamserver 的 `DEFAULT_SCREEN_UDP_PORT` 对齐。
///
/// agent 不依赖 teamserver crate，无法直接引用那个常量，所以这里单独定义
/// 一份；两处不一致会被验收脚本的端口断言抓到。
const SCREEN_UDP_DEFAULT_PORT: u16 = 2601;

/// 发端本机 IPv4 绑定地址：任意网卡、由系统分配临时端口。
///
/// 发端不需要固定端口——teamserver 用 `recv_from` 记下的源地址回包，
/// 让操作系统挑一个空闲端口最省事，也避免和本机其他服务抢端口。
const SCREEN_UDP_BIND_ADDR_V4: &str = "0.0.0.0:0";

/// 发端本机 IPv6 绑定地址：必须与解析出的 peer 地址族一致。
const SCREEN_UDP_BIND_ADDR_V6: &str = "[::]:0";

/// 按对端地址族选择本机绑定地址。
fn screen_udp_bind_addr_for_peer(peer: SocketAddr) -> &'static str {
    if peer.is_ipv6() { SCREEN_UDP_BIND_ADDR_V6 } else { SCREEN_UDP_BIND_ADDR_V4 }
}

/// 屏幕 UDP 套接字目标内核收发缓冲大小（4 MiB）。
///
/// Windows 默认 UDP 缓冲约 64 KiB，60/90 fps 关键帧突发放包容易触顶触发
/// `WouldBlock` 或内核直接丢包；放大到 4 MiB 显著降低 NACK 与抖动。
const SCREEN_UDP_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// 单次 `pump` / 发送帧后最多从发件箱冲刷多少个数据报。
///
/// 多 FEC 块大帧的 IDR 可达 1020 个数据报，如果一次 `send_to` 全量倾泻，
/// 会瞬间打满中继/接收端内核缓冲（实测默认 64 KiB 缓冲会丢 3~8% 分片）。
/// 48 × ~1.2 KiB ≈ 58 KiB，单拍突发不超过常见 64 KiB 接收缓冲；60fps 下
/// 约 2.9k 包/秒，1020 片 IDR 约 21 拍（350ms）平滑发完，仍在放宽后的
/// 大帧重组窗口内；普通 P 帧一拍内全部发走。
const SCREEN_BURST_FLUSH_BUDGET: usize = 48;

/// 2590 启动载荷里「仅端口」形态的长度：动作 1 字节 + 端口 2 字节。
const SCREEN_ENDPOINT_PORT_ONLY_LEN: usize = 3;

/// 2590 启动载荷里主机名长度字段的偏移（动作 1 + 端口 2）。
const SCREEN_ENDPOINT_HOST_LEN_OFFSET: usize = 3;

/// 2590 启动载荷里主机名字节流的起始偏移（再跳过 1 字节长度字段）。
const SCREEN_ENDPOINT_HOST_OFFSET: usize = 4;

/// 屏幕 UDP 发端的全部运行状态。
///
/// 生命周期：2590 启动命令解析出 UDP 端点后由 [`Self::try_open`] 创建；
/// 2590 停止命令、推流管道销毁或连续失败自动停流时整体 `drop`，
/// 底下的 `UdpSocket` 随之关闭。
pub(super) struct ScreenUdpTransport {
    /// 已绑定到本机临时端口的非阻塞 UDP 套接字。
    socket: UdpSocket,
    /// teamserver 屏幕中转端地址；所有出站数据报都发到这里。
    peer: SocketAddr,
    /// 分片 / FEC / 重传 / 保活 / 重组共用状态机，与 teamserver 同一份实现。
    channel: ScreenChannel,
    /// 单调微秒时钟，通道内部所有时限比较都以它为基准。
    clock: ScreenClock,
    /// 对端请求过关键帧、但还没被推流循环消费掉。
    keyframe_pending: bool,
    /// 发送失败累计次数（发送队列满、内核 `WouldBlock` 都算），仅供排障。
    send_failures: u64,
    /// 与屏幕 lane 共用同一个 socket 的 KCP 会话；`None` 表示从未建立或已判定死链。
    ///
    /// 包成 `Arc<Mutex<_>>` 是因为 BOF 线程也要直接收发这条流（`SlTransportSend`
    /// / `SlTransportRecv`），而屏幕循环还要同时 tick 同一个会话。
    kcp: Option<Arc<Mutex<KcpSession>>>,
    /// KCP 待发数据报；与屏幕 lane 的发件箱分开，避免一次 NACK 风暴把屏幕帧挤掉。
    kcp_outbox: Vec<Vec<u8>>,
    /// 上一次 KCP tick 的毫秒时刻；`None` 表示这一轮还没跑过第一拍。
    ///
    /// 必须是 `Option`：若用 0 兜底，`is_dead_link` 会在首拍就把一个刚建好的
    /// 会话判死（它的存活判断基于「距离上次活动多少毫秒」）。
    last_kcp_tick_ms: Option<u32>,
    /// 收到 2606 ControlWake：让主循环提前结束睡眠去拉 HTTP 任务。
    wake_requested: bool,
}

impl std::fmt::Debug for ScreenUdpTransport {
    /// 手写 `Debug`：`ScreenChannel` 与 `UdpSocket` 的内部字段对日志没价值，
    /// 只暴露排障真正会看的三个量。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScreenUdpTransport")
            .field("peer", &self.peer)
            .field("keyframe_pending", &self.keyframe_pending)
            .field("send_failures", &self.send_failures)
            .field("kcp_active", &self.kcp.is_some())
            .finish_non_exhaustive()
    }
}

impl ScreenUdpTransport {
    /// 尝试建立 UDP 发端，失败返回 `None`。
    ///
    /// 主机名解析优先级（高 → 低）：
    /// 1. 2590 启动载荷自带的主机名；
    /// 2. 配置里的 `screen_udp_host`（编译期环境变量 / 命令行）；
    /// 3. 回调 URL 的主机名。
    ///
    /// 端口以载荷为准；载荷没给端口时用配置端口，配置也没给就用 2601。
    ///
    /// 任何一步失败都只打警告并返回 `None`：UDP 是加速通道，不是可用性前提。
    /// 退回 TCP 回调虽然多几十毫秒，但推流不会中断。
    pub(super) fn try_open(
        agent_id: u32,
        session_key: &[u8; 32],
        config: &SpecterConfig,
        endpoint: (Option<String>, u16),
        announce_screen: bool,
        existing_kcp: Option<Arc<Mutex<KcpSession>>>,
    ) -> Option<Self> {
        // 第一步：定主机名。载荷里的值即使只有空白也当没给。
        let (payload_host, payload_port) = endpoint;
        let host = match payload_host.map(|host| host.trim().to_string()) {
            Some(host) if !host.is_empty() => host,
            _ => match config
                .screen_udp_host
                .as_deref()
                .map(str::trim)
                .filter(|host| !host.is_empty())
            {
                Some(host) => host.to_string(),
                None => match host_from_url(&config.callback_url) {
                    Some(host) => host,
                    None => {
                        warn!(
                            url = %config.callback_url,
                            "无法从回调 URL 解析出屏幕 UDP 主机名，跳过 UDP"
                        );
                        return None;
                    }
                },
            },
        };

        // 第二步：定端口。载荷解析器已经拒绝 0，这里再兜一层防止配置写 0。
        let port = if payload_port != 0 {
            payload_port
        } else if config.screen_udp_port != 0 {
            config.screen_udp_port
        } else {
            SCREEN_UDP_DEFAULT_PORT
        };

        // 第三步：解析地址。只取第一个结果：屏幕中转端是单点，不需要多路。
        // 统一用方括号格式化 IPv6，兼容配置/载荷里写的裸 `::1`。
        let address = red_cell_common::net::format_host_port(&host, port);
        let peer = match address.to_socket_addrs() {
            Ok(mut addresses) => match addresses.next() {
                Some(address) => address,
                None => {
                    warn!(%host, port, "屏幕 UDP 主机名没有解析出任何地址，跳过 UDP");
                    return None;
                }
            },
            Err(error) => {
                warn!(%error, %host, port, "屏幕 UDP 地址解析失败，跳过 UDP");
                return None;
            }
        };

        // 第四步：建非阻塞套接字。按 peer 地址族选择 IPv4/IPv6 绑定，
        // 否则 IPv6 peer 会因地址族不匹配无法 send_to。阻塞套接字会让单线程
        // 主循环卡死在这里。
        let bind_addr = screen_udp_bind_addr_for_peer(peer);
        let socket = match UdpSocket::bind(bind_addr) {
            Ok(socket) => socket,
            Err(error) => {
                warn!(%error, %bind_addr, "屏幕 UDP 套接字创建失败，退回 TCP 回调发送");
                return None;
            }
        };
        if let Err(error) = socket.set_nonblocking(true) {
            warn!(%error, "屏幕 UDP 套接字无法设为非阻塞，退回 TCP 回调发送");
            return None;
        }
        configure_udp_socket_buffers(&socket);

        // 第五步：建通道状态机。会话密钥必须与 teamserver 侧完全一致，
        // 否则 `ScreenKey::derive` 产出的两把钥匙对不上，所有包都会被判坏包。
        let clock = ScreenClock::new();
        let channel = match ScreenChannel::new(agent_id, session_key, clock.now_us()) {
            Ok(channel) => channel,
            Err(error) => {
                warn!(%error, "屏幕 UDP 通道初始化失败，退回 TCP 回调发送");
                return None;
            }
        };

        info!(peer = %peer, %host, port, announce_screen, "屏幕 UDP 传输已就绪");
        // KCP 的连接号由会话密钥派生：两侧拿同一把 key 就得到同一个 conv，
        // 不额外协商，也不会因为 agent 重启而串会话。切换端点时复用旧会话，
        // 避免 seq 从 0 重来被对端判成重复段。
        let kcp = Some(existing_kcp.unwrap_or_else(|| {
            Arc::new(Mutex::new(KcpSession::from_session_id(agent_id, session_key)))
        }));
        let mut transport = Self {
            socket,
            peer,
            channel,
            clock,
            keyframe_pending: false,
            send_failures: 0,
            kcp,
            kcp_outbox: Vec::new(),
            last_kcp_tick_ms: None,
            wake_requested: false,
        };

        // 真实推流才立即发屏幕保活；独立 KCP 通道先静默，由 KCP announce 注册 peer。
        if announce_screen {
            if let Err(error) = transport.channel.send_keepalive_now(transport.clock.now_us()) {
                warn!(%error, "屏幕 UDP 建链保活入队失败");
            }
            transport.flush_screen_outbox();
        }
        Some(transport)
    }

    /// 推进一拍：收包 → 跑状态机 → 发包 → 处理事件。
    ///
    /// 每拍（约一个帧间隔）调用一次，且必须**无条件**调用：即使这一拍采集失败，
    /// NACK、保活包和对端请求也要及时处理，否则对端会误判链路已断。
    pub(super) fn pump(&mut self) {
        let now_us = self.clock.now_us();
        self.drain_incoming(now_us);

        // 先 poll 再取发件箱：poll 会顺手生成 NACK / 保活包，必须同一拍带走。
        // 每拍最多冲刷固定预算，避免大关键帧一次性灌爆对端缓冲。
        let actions = self.channel.poll(now_us);
        self.flush_screen_outbox_budget(SCREEN_BURST_FLUSH_BUDGET);
        self.handle_actions(actions);
        // 屏幕 lane 收尾后顺手推一拍 KCP：两条 lane 共用一个 socket，
        // 但状态机、发件箱、超时判定完全独立。
        self.pump_kcp();
    }

    /// 把一帧裸载荷交给通道分片发送，返回是否成功入队。
    ///
    /// 失败只丢这一帧：接收端会按序号缺口触发 NACK / 关键帧请求，
    /// 下一帧 IDR 就能恢复画面，不需要停流。
    pub(super) fn send_video_frame(
        &mut self,
        payload: &[u8],
        is_idr: bool,
        encoder_hardware: Option<bool>,
    ) -> bool {
        let now_us = self.clock.now_us();
        if let Err(error) =
            self.channel.send_frame_with_encoder(payload, is_idr, encoder_hardware, now_us)
        {
            // 走到这里只有两种可能：发件箱还没被内核收走（背压），
            // 或者单帧分片数超过 u16（1200 字节一片，需要 ≈78 MB 的帧）。
            // 带上当前发件箱深度：队列满时能直接看出积压了多少数据报，
            // 是判断「帧太大」还是「链路太慢」的关键线索。
            warn!(
                %error,
                bytes = payload.len(),
                is_idr,
                outbox = self.channel.outbox_len(),
                "屏幕 UDP 帧入队失败（发送队列满或分片溢出）"
            );
            self.send_failures = self.send_failures.saturating_add(1);
            return false;
        }

        // 立刻冲刷预算内的数据报：UDP 没有连接建立成本，小帧一拍发完；
        // 大关键帧剩余分片由后续 pump 每拍继续平滑排空。
        self.flush_screen_outbox_budget(SCREEN_BURST_FLUSH_BUDGET);
        true
    }

    /// 把屏幕通道发件箱最多 `budget` 个数据报发到 peer。
    fn flush_screen_outbox_budget(&mut self, budget: usize) {
        let peer = self.peer;
        for _ in 0..budget {
            let Some(datagram) = self.channel.pop_outgoing() else {
                break;
            };
            if let Err(error) = self.socket.send_to(&datagram, peer) {
                self.note_send_failure(&error, datagram.len());
            }
        }
    }

    /// 把屏幕通道发件箱全部排空到 peer（建链阶段与控制路径使用）。
    fn flush_screen_outbox(&mut self) {
        self.flush_screen_outbox_budget(usize::MAX);
    }

    /// 取走「对端请求关键帧」标志；返回 `true` 表示下一拍要强制 IDR。
    pub(super) fn take_keyframe_request(&mut self) -> bool {
        let pending = self.keyframe_pending;
        self.keyframe_pending = false;
        pending
    }

    /// 当前 UDP 目标端口，供屏幕启动命令判断是否复用已有实时通道。
    pub(super) fn peer_port(&self) -> u16 {
        self.peer.port()
    }

    /// 当前通道统计快照，停流时打一条汇总日志用。
    pub(super) fn stats(&self) -> ChannelStats {
        self.channel.stats()
    }

    /// 发送失败累计次数，停流日志用。
    pub(super) fn send_failures(&self) -> u64 {
        self.send_failures
    }

    /// 把内核里已到达的数据报全部取走，交给通道状态机。
    ///
    /// 不做源地址过滤：teamserver 可能位于 NAT 或反向代理后面，回包源端口
    /// 不一定等于我方的发送目标。真正的鉴别交给通道层的会话密钥与
    /// agent_id 校验，坏包由 `datagrams_rejected` 计数过滤掉。
    fn drain_incoming(&mut self, now_us: u64) {
        // 缓冲区按 UDP 数据报上限开，多出来的字节会被内核截断并记丢弃。
        let mut buffer = [0u8; SCREEN_UDP_RECV_BUFFER_LEN];
        loop {
            match self.socket.recv_from(&mut buffer) {
                Ok((length, _source)) => {
                    // KCP lane 必须先分流：同一个 socket 上的 KCP 包交给
                    // `ScreenChannel` 会被判坏包，把拒绝计数刷成噪音。
                    if let Some(datagram) = super::screen_udp_kcp::try_take_kcp(&buffer[..length]) {
                        let mut inbound_messages = Vec::new();
                        if let Some(slot) = self.kcp.as_ref() {
                            match slot.lock() {
                                Ok(mut session) => {
                                    // ACK / 窗口通告都要立刻回，不能等下一拍 tick。
                                    let replies = session
                                        .on_datagram(datagram, super::screen_udp_kcp::elapsed_ms());
                                    self.kcp_outbox.extend(replies);
                                    // 抽干服务端主动下发的实时下行消息（例如 2600 键鼠输入与 RTT 探针）。
                                    while let Some(msg) = session.recv() {
                                        inbound_messages.push(msg);
                                    }
                                }
                                Err(_) => warn!("KCP 会话锁中毒，丢弃本个数据报"),
                            }
                            // 会话可能刚收到完整消息或推进了接收窗口：立即唤醒阻塞在
                            // SlTransportRecv 里的 BOF 线程，而不是等下一次轮询。
                            crate::bof_transport::notify_transport_progress();
                        }
                        self.flush_kcp_outbox();
                        let mut kcp_replies: Vec<(u32, u32, Vec<u8>)> = Vec::new();
                        for msg in inbound_messages {
                            if let Some((channel, _, _)) = parse_kcp_downlink_message(&msg)
                                && channel == super::kcp_channels::KCP_CHAN_CONTROL_WAKE
                            {
                                self.wake_requested = true;
                                continue;
                            }
                            if let Some(reply) = handle_kcp_downlink_message(&msg) {
                                kcp_replies.push(reply);
                            }
                        }
                        for (chan, req_id, payload) in kcp_replies {
                            let _ = self.send_kcp_channel(chan, req_id, &payload);
                        }
                        continue;
                    }
                    let actions = self.channel.on_datagram(&buffer[..length], now_us);
                    self.handle_actions(actions);
                }
                // 非阻塞套接字取空后返回 `WouldBlock`，代表这一拍收完了。
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => {
                    // 单次接收失败不该停流：下一拍还会重试。
                    warn!(%error, "屏幕 UDP 接收失败");
                    break;
                }
            }
        }
    }

    /// 统一处理通道事件。
    ///
    /// 这里刻意不做「出错就重建通道」：重建会把帧序号打回 0，
    /// AES-256-CTR 的 nonce 随之复用，等于把画面明文送上网。
    fn handle_actions(&mut self, actions: Vec<ChannelAction>) {
        for action in actions {
            match action {
                ChannelAction::IdrRequested { suggested_seq } => {
                    self.keyframe_pending = true;
                    debug!(suggested_seq, "对端请求关键帧，下一拍强制 IDR");
                }
                ChannelAction::PeerDead => {
                    // 严禁 `reset`：见模块文档的 nonce 纪律。
                    warn!("屏幕 UDP 对端已静默超时；保持会话，等待回调通道恢复");
                }
                ChannelAction::ProtocolError { error } => {
                    // 通道层已判定可恢复，记一条就够，不打断推流。
                    warn!(%error, "屏幕 UDP 协议层错误（可恢复）");
                }
                ChannelAction::Frame { frame_seq, is_idr, bytes, .. } => {
                    // 发端只发不收：能走到这里是本机自己发出的帧被回环回来，
                    // 直接忽略即可，不要误当成需要解码的画面。
                    debug!(frame_seq, is_idr, bytes = bytes.len(), "忽略回环交付的屏幕帧");
                }
                ChannelAction::FrameDropped { frame_seq, missing } => {
                    // 重组窗口（200 ms）内没凑齐分片。接收端会靠下一帧 IDR 恢复，
                    // 这里只记录，不停流。
                    warn!(frame_seq, missing, "屏幕 UDP 帧在重组窗口内未还原");
                }
            }
        }
    }

    /// 是否存在尚未确认的 KCP 发送数据（用于决定睡眠轮询频率）。
    pub(super) fn kcp_in_flight(&self) -> bool {
        if !self.kcp_outbox.is_empty() {
            return true;
        }
        self.kcp
            .as_ref()
            .and_then(|slot| slot.lock().ok())
            .is_some_and(|session| session.sender.in_flight() > 0)
    }

    /// 取共享 KCP 会话句柄（切换 UDP 端点时跨传输复用）。
    pub(super) fn kcp_handle(&self) -> Option<Arc<Mutex<KcpSession>>> {
        self.kcp.clone()
    }

    /// 取走并清除 ControlWake 标记。
    pub(super) fn take_wake_request(&mut self) -> bool {
        std::mem::take(&mut self.wake_requested)
    }

    /// 取 KCP 会话句柄，供 BOF 线程直接收发。
    ///
    /// 锁中毒（持锁线程 panic）时返回 `None`，让 BOF 侧拿到 `-1` 而不是把
    /// panic 顺着 FFI 边界扔进宿主进程。
    pub(super) fn kcp_session(&self) -> Option<Arc<Mutex<KcpSession>>> {
        self.kcp.as_ref().filter(|slot| slot.lock().is_ok()).map(Arc::clone)
    }

    /// 通过共享 KCP lane 发送一条带通道号和 request_id 的回调消息。
    ///
    /// 成功入队后立刻推进一拍 KCP 并冲刷发件箱：下载回调和 BOF 回执都走
    /// 这里，等下一帧才发会平白多一帧延迟。窗口不足时**不**推进也不发，
    /// 由调用方把整条消息放进 [`crate::agent::kcp_push::KcpPushQueue`] 重试；
    /// 半条消息入队会让接收侧 `frg` 重组直接失败。
    pub(in crate::agent) fn send_kcp_channel(
        &mut self,
        channel: u32,
        request_id: u32,
        payload: &[u8],
    ) -> SendOutcome {
        let Some(slot) = self.kcp.as_ref().cloned() else {
            return SendOutcome::NoSession;
        };
        // Rust 侧回调都带 request_id，统一发 v2 头；BOF 的 FFI 没有这个字段，
        // 仍走 v1，由 `send_on_session` 兜住。
        let outcome = crate::bof_transport::send_on_session_with_request_id(
            &slot,
            channel,
            Some(request_id),
            payload,
        );
        if matches!(&outcome, SendOutcome::Accepted(_)) {
            let now = super::screen_udp_kcp::elapsed_ms();
            match slot.lock() {
                Ok(mut session) => {
                    let datagrams = session.tick(now);
                    self.kcp_outbox.extend(datagrams);
                }
                Err(_) => warn!("KCP 会话锁中毒，跳过本次立即冲刷"),
            }
            self.flush_kcp_outbox();
        }
        outcome
    }

    /// 立即推进一拍 KCP 并排空发件箱，供独立推流线程响应主循环写包唤醒。
    pub(super) fn flush_kcp_now(&mut self) {
        let now = super::screen_udp_kcp::elapsed_ms();
        if let Some(slot) = self.kcp.as_ref() {
            match slot.lock() {
                Ok(mut session) => {
                    self.kcp_outbox.extend(session.tick(now));
                }
                Err(_) => warn!("KCP 会话锁中毒，跳过本次立即冲刷"),
            }
        }
        self.flush_kcp_outbox();
    }

    /// 推进 KCP lane 一拍。
    ///
    /// 节拍独立于屏幕帧：只要两次 tick 之间不短于 [`KCP_TICK_INTERVAL_MS`]
    /// 即可。推流停摆时 `pump` 会被帧间隔拖着变慢，KCP 的重传计时因此偏大，
    /// 这是已知代价，换来的是一条 lane 完全不依赖另一条的存活。
    fn pump_kcp(&mut self) {
        let now = super::screen_udp_kcp::elapsed_ms();
        let due =
            self.last_kcp_tick_ms.is_none_or(|last| now.wrapping_sub(last) >= KCP_TICK_INTERVAL_MS);
        if !due {
            return;
        }
        self.last_kcp_tick_ms = Some(now);

        let mut dead_conv = None;
        if let Some(slot) = self.kcp.as_ref() {
            match slot.lock() {
                Ok(mut session) => {
                    let datagrams = session.tick(now);
                    self.kcp_outbox.extend(datagrams);
                    if session.is_dead_link(now) {
                        dead_conv = Some(session.conv());
                    }
                }
                Err(_) => warn!("KCP 会话锁中毒，跳过本拍推进"),
            }
        }

        if let Some(conv) = dead_conv {
            // 死链只关 KCP lane：屏幕 lane 有自己的保活与关键帧恢复，
            // 绝不能因为文件传输卡住就连带重置（那会复用 AES-CTR nonce）。
            // 先保留本拍 tick 产生的待发数据报由下方 flush 统一发出（包含
            // 判死前的最后重传/关闭通知），发完再清空，避免静默丢包。
            warn!(conv, "KCP 链路判定已死，关闭 KCP lane（屏幕 lane 不受影响）");
            self.kcp = None;
        }

        self.flush_kcp_outbox();
        // 死链清理后 outbox 已排空；防御性清一次，防止新包误挂在死会话上。
        if dead_conv.is_some() {
            self.kcp_outbox.clear();
        }
    }

    /// 把 KCP 发件箱排空到 peer。
    ///
    /// 先 `mem::take` 再发送：`note_send_failure` 要 `&mut self`，持有
    /// `Vec::drain` 的借用会和它冲突。
    fn flush_kcp_outbox(&mut self) {
        if self.kcp_outbox.is_empty() {
            return;
        }
        let peer = self.peer;
        let outbox = std::mem::take(&mut self.kcp_outbox);
        for datagram in outbox {
            if let Err(error) = self.socket.send_to(&datagram, peer) {
                self.note_send_failure(&error, datagram.len());
            }
        }
    }

    /// 记一次发送失败。
    ///
    /// `WouldBlock` 不刷日志：它只表示内核发送队列暂时满，是正常背压，
    /// 每帧打一条会把日志冲垮。
    fn note_send_failure(&mut self, error: &std::io::Error, bytes: usize) {
        if error.kind() != ErrorKind::WouldBlock {
            warn!(%error, bytes, "屏幕 UDP 数据报发送失败");
        }
        self.send_failures = self.send_failures.saturating_add(1);
    }
}

/// 解析 2590 启动载荷里的 UDP 端点。
///
/// 载荷布局（与 master 的 `buildScreenStreamPayload` 一致）：
/// ```text
/// [0]      动作字节，1 = 启动
/// [1..3]   端口，大端 u16
/// [3]      主机名长度（可选字段）
/// [4..]    主机名字节流（UTF-8）
/// ```
///
/// 返回 `(主机名, 端口)`；`None` 表示载荷不足以给出端点。
/// 主机名缺失或越界时仍返回端口，交给调用方回落到配置 / 回调 URL。
pub(super) fn parse_screen_endpoint(payload: &[u8]) -> Option<(Option<String>, u16)> {
    // 少于「动作 + 端口」三字节，等于没给端口。
    if payload.len() < SCREEN_ENDPOINT_PORT_ONLY_LEN {
        return None;
    }
    let port = u16::from_be_bytes([payload[1], payload[2]]);
    if port == 0 {
        // 端口 0 不是合法目标，宁可退回 TCP 也不发到黑洞。
        return None;
    }

    // 恰好三字节：只有动作 + 端口。
    if payload.len() == SCREEN_ENDPOINT_PORT_ONLY_LEN {
        return Some((None, port));
    }

    let host_length = usize::from(payload[SCREEN_ENDPOINT_HOST_LEN_OFFSET]);
    if host_length == 0 {
        // 显式给了长度字段但长度为 0，等价于「不带主机名」。
        return Some((None, port));
    }

    let host_start = SCREEN_ENDPOINT_HOST_OFFSET;
    // `saturating_add` + 越界判断：恶意/截断载荷不能触发 panic。
    let host_end = host_start.saturating_add(host_length);
    if host_end > payload.len() {
        return Some((None, port));
    }

    match std::str::from_utf8(&payload[host_start..host_end]) {
        Ok(host) if !host.is_empty() => Some((Some(host.to_string()), port)),
        Ok(_) => Some((None, port)),
        // 非法 UTF-8 说明载荷已经不可信，整体放弃，别把半个主机名发出去。
        Err(_) => None,
    }
}

/// 分派服务端经由屏幕 UDP/KCP 主动下发的实时下行消息（例如 2600 键鼠输入、2610 剪切板与 RTT 探针）。
///
/// 线格式与上行一致：`[chan | V2_FLAG LE u32][request_id LE u32][payload]`（兼容 v1 无 request_id）。
/// 若消息需要即时回包（例如 2610 剪切板回执），返回 `Some((channel, request_id, payload))`。
/// 拆出 KCP 下行消息的 `(通道号, request_id, 正文)`。
fn parse_kcp_downlink_message(message: &[u8]) -> Option<(u32, u32, &[u8])> {
    const CHAN_HEAD_LEN: usize = 4;
    const V2_HEAD_LEN: usize = 8;
    if message.len() < CHAN_HEAD_LEN {
        return None;
    }
    let word = u32::from_le_bytes([message[0], message[1], message[2], message[3]]);
    let is_v2 = word & super::kcp_channels::KCP_CHANNEL_V2_FLAG != 0;
    let channel = if is_v2 { word & !super::kcp_channels::KCP_CHANNEL_V2_FLAG } else { word };
    if is_v2 {
        if message.len() < V2_HEAD_LEN {
            return None;
        }
        let req_id = u32::from_le_bytes([message[4], message[5], message[6], message[7]]);
        Some((channel, req_id, &message[V2_HEAD_LEN..]))
    } else {
        Some((channel, 0, &message[CHAN_HEAD_LEN..]))
    }
}

fn handle_kcp_downlink_message(message: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (channel, request_id, body) = parse_kcp_downlink_message(message)?;

    match channel {
        super::kcp_channels::KCP_CHAN_SCREEN_INPUT => {
            // WS-E：实时键鼠输入由 input-rt 插件处理；agent 只传递当前采集显示器矩形。
            #[cfg(all(windows, target_arch = "x86_64"))]
            {
                let envelope = crate::dispatch::input::realtime_envelope(body);
                if matches!(
                    crate::plugin::handle_realtime(
                        crate::plugin::INPUT_RT_PLUGIN,
                        channel,
                        &envelope,
                    ),
                    crate::plugin::RealtimeOutcome::Unavailable
                ) {
                    debug!(channel, "KCP input plugin unavailable; dropping realtime batch");
                }
            }
            #[cfg(not(all(windows, target_arch = "x86_64")))]
            {
                let _ = body;
            }
            None
        }
        super::kcp_channels::KCP_CHAN_CLIPBOARD => {
            // WS-E：实时剪贴板完全由插件处理；插件未加载（资产缺失/加载失败）时
            // 丢弃本条请求并记日志，agent 内已不再保留原生剪贴板实现。
            #[cfg(all(windows, target_arch = "x86_64"))]
            {
                match crate::plugin::handle_realtime(
                    crate::plugin::CLIPBOARD_RT_PLUGIN,
                    channel,
                    body,
                ) {
                    crate::plugin::RealtimeOutcome::Handled(Some(reply)) => {
                        Some((channel, request_id, reply))
                    }
                    crate::plugin::RealtimeOutcome::Handled(None) => None,
                    crate::plugin::RealtimeOutcome::Unavailable => {
                        debug!(
                            channel,
                            "KCP clipboard plugin unavailable; dropping realtime request"
                        );
                        None
                    }
                }
            }
            #[cfg(not(all(windows, target_arch = "x86_64")))]
            {
                let _ = (body, request_id);
                None
            }
        }
        super::kcp_channels::KCP_CHAN_RTT_PROBE => {
            // 仅触发 KCP 层 ACK 采样 RTT，无需额外业务处理。
            None
        }
        super::kcp_channels::KCP_CHAN_CONTROL_WAKE => None,
        other => {
            debug!(channel = other, bytes = body.len(), "忽略未订阅的 KCP 下行通道消息");
            None
        }
    }
}

/// 为屏幕 UDP 套接字尽力放大内核收发缓冲（`SO_SNDBUF` / `SO_RCVBUF`）。
///
/// 放大失败只打警告不阻断发流，避免受限环境下误退回 TCP 回调。
fn configure_udp_socket_buffers(socket: &UdpSocket) {
    let sock_ref = socket2::SockRef::from(socket);
    if let Err(error) = sock_ref.set_send_buffer_size(SCREEN_UDP_SOCKET_BUFFER_BYTES) {
        warn!(%error, target = SCREEN_UDP_SOCKET_BUFFER_BYTES, "屏幕 UDP SO_SNDBUF 扩容失败");
    }
    if let Err(error) = sock_ref.set_recv_buffer_size(SCREEN_UDP_SOCKET_BUFFER_BYTES) {
        warn!(%error, target = SCREEN_UDP_SOCKET_BUFFER_BYTES, "屏幕 UDP SO_RCVBUF 扩容失败");
    }
    debug!(
        send_buf = sock_ref.send_buffer_size().unwrap_or(0),
        recv_buf = sock_ref.recv_buffer_size().unwrap_or(0),
        "屏幕 UDP 套接字内核缓冲已配置"
    );
}

/// 从回调 URL 里取主机名（不含端口）。
///
/// 只做推流场景够用的最小解析：去 scheme、截路径/查询、按最后一个冒号切端口。
/// 不能复用 `crate::transport::parse_url`——那个函数私有，而且对 IPv6
/// 字面量没有特殊处理。
fn host_from_url(url: &str) -> Option<String> {
    let after_scheme = match url.split_once("://") {
        Some((_, rest)) => rest,
        None => url,
    };
    // 截掉路径、查询串和锚点，只留 authority 部分。
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return None;
    }

    // IPv6 字面量用方括号包着，原样保留方括号：
    // `([::1], 2601)` 交给 `to_socket_addrs` 能正确解析成 socket 地址。
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        return Some(format!("[{}]", &rest[..close]));
    }

    match authority.rsplit_once(':') {
        // 冒号后面全是数字才当作端口，否则整个 authority 都是非法的。
        Some((host, port))
            if !host.is_empty() && port.chars().all(|character| character.is_ascii_digit()) =>
        {
            Some(host.to_string())
        }
        Some(_) => None,
        None => Some(authority.to_string()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 测试用端口，取非零且非缺省值，避免「恰好等于 2601」蒙对。
    const TEST_PORT: u16 = 2607;

    /// 组装一个「动作 + 端口」的最小载荷。
    fn port_only(port: u16) -> Vec<u8> {
        let mut payload = vec![1u8];
        payload.extend_from_slice(&port.to_be_bytes());
        payload
    }

    #[test]
    fn parse_endpoint_rejects_short_payload() {
        assert!(parse_screen_endpoint(&[]).is_none());
        assert!(parse_screen_endpoint(&[1]).is_none());
        assert!(parse_screen_endpoint(&[1, 0x0A]).is_none());
    }

    #[test]
    fn parse_endpoint_accepts_port_only() {
        assert_eq!(parse_screen_endpoint(&port_only(TEST_PORT)), Some((None, TEST_PORT)));
    }

    #[test]
    fn parse_endpoint_rejects_zero_port() {
        assert!(parse_screen_endpoint(&port_only(0)).is_none());
    }

    #[test]
    fn parse_endpoint_treats_zero_host_length_as_absent() {
        let mut payload = port_only(TEST_PORT);
        payload.push(0);
        assert_eq!(parse_screen_endpoint(&payload), Some((None, TEST_PORT)));
    }

    #[test]
    fn parse_endpoint_reads_host() {
        let mut payload = port_only(TEST_PORT);
        payload.push(14);
        payload.extend_from_slice(b"agent.example.");
        // 长度字段 14 与后面 14 字节恰好对齐，无需再截断。
        assert_eq!(
            parse_screen_endpoint(&payload),
            Some((Some(String::from("agent.example.")), TEST_PORT))
        );
    }

    #[test]
    fn parse_endpoint_falls_back_to_port_when_host_truncated() {
        let mut payload = port_only(TEST_PORT);
        payload.push(9);
        payload.extend_from_slice(b"abc");
        // 声明 9 字节但只给了 3 字节，主机名作废，端口仍然有效。
        assert_eq!(parse_screen_endpoint(&payload), Some((None, TEST_PORT)));
    }

    #[test]
    fn parse_endpoint_rejects_invalid_utf8_host() {
        let mut payload = port_only(TEST_PORT);
        payload.push(2);
        payload.extend_from_slice(&[0xFF, 0xFE]);
        assert!(parse_screen_endpoint(&payload).is_none());
    }

    #[test]
    fn host_from_url_strips_scheme_and_port() {
        assert_eq!(host_from_url("https://127.0.0.1:40056/"), Some(String::from("127.0.0.1")));
        assert_eq!(host_from_url("http://example.com/path?q=1"), Some(String::from("example.com")));
        assert_eq!(host_from_url("example.com"), Some(String::from("example.com")));
    }

    #[test]
    fn host_from_url_keeps_ipv6_brackets() {
        assert_eq!(
            host_from_url("https://[2001:db8::1]:2601/"),
            Some(String::from("[2001:db8::1]"))
        );
        assert_eq!(host_from_url("[::1]:2601"), Some(String::from("[::1]")));
    }

    #[test]
    fn host_from_url_rejects_non_numeric_port() {
        assert_eq!(host_from_url("https://example.com:not-a-port/"), None);
        assert_eq!(host_from_url(""), None);
    }

    #[test]
    fn try_open_supports_ipv6_loopback_peer() {
        let server = match UdpSocket::bind("[::1]:0") {
            Ok(socket) => socket,
            Err(_) => return, // 测试机禁用 IPv6 loopback 时跳过
        };
        let port = server.local_addr().unwrap().port();
        server.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let config = SpecterConfig::default();
        let transport = ScreenUdpTransport::try_open(
            0x0042_7A11,
            &[0x5A; 32],
            &config,
            (Some("::1".to_owned()), port),
            true,
            None,
        )
        .expect("IPv6 screen UDP transport should open");
        assert!(transport.peer.is_ipv6());
        let mut buf = [0u8; 2048];
        let (len, source) = server.recv_from(&mut buf).expect("receive keepalive");
        assert!(len > 0);
        assert!(source.is_ipv6(), "source={source}");
    }

    #[test]
    fn bind_addr_follows_peer_address_family() {
        let v4: SocketAddr = "127.0.0.1:2601".parse().unwrap();
        let v6: SocketAddr = "[::1]:2601".parse().unwrap();
        assert_eq!(screen_udp_bind_addr_for_peer(v4), "0.0.0.0:0");
        assert_eq!(screen_udp_bind_addr_for_peer(v6), "[::]:0");
    }

    #[test]
    fn control_wake_downlink_is_parsed_and_consumed_without_reply() {
        let word = super::super::kcp_channels::KCP_CHAN_CONTROL_WAKE
            | super::super::kcp_channels::KCP_CHANNEL_V2_FLAG;
        let mut message = word.to_le_bytes().to_vec();
        message.extend_from_slice(&0u32.to_le_bytes());
        let (channel, request_id, body) =
            parse_kcp_downlink_message(&message).expect("ControlWake 应可解析");
        assert_eq!(channel, super::super::kcp_channels::KCP_CHAN_CONTROL_WAKE);
        assert_eq!(request_id, 0);
        assert!(body.is_empty());
        assert!(handle_kcp_downlink_message(&message).is_none(), "控制唤醒无需回执");
    }

    /// KCP 2610 下行必须由实时剪贴板插件处理：回执保留 request_id 且能解码。
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn clipboard_downlink_is_answered_by_realtime_plugin() {
        use red_cell_common::clipboard::{
            ClipboardRequest, ClipboardStatus, decode_response, encode_request,
        };

        let payload = encode_request(&ClipboardRequest::get()).expect("clipboard Get encodes");
        let word = super::super::kcp_channels::KCP_CHAN_CLIPBOARD
            | super::super::kcp_channels::KCP_CHANNEL_V2_FLAG;
        let mut message = word.to_le_bytes().to_vec();
        message.extend_from_slice(&0x1234u32.to_le_bytes());
        message.extend_from_slice(&payload);

        let (channel, request_id, reply) =
            handle_kcp_downlink_message(&message).expect("clipboard plugin must reply");
        assert_eq!(channel, super::super::kcp_channels::KCP_CHAN_CLIPBOARD);
        assert_eq!(request_id, 0x1234);
        let response = decode_response(&reply).expect("clipboard reply must decode");
        assert_eq!(
            response.status,
            ClipboardStatus::Ok,
            "clipboard Get failed inside plugin: {}",
            response.text
        );
    }
}
