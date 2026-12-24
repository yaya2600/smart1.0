//! SmartLink 屏幕流的服务端 UDP 入口（M1/U3），运行在单进程 master 内。
//!
//! 职责边界：
//! - 只负责「收包 → 按 agent 路由到通道 → 把还原出的整帧投进 [`FrameSink`]」；
//! - 不碰 H.264、不碰渲染，也不做 RBAC —— 消费方直接从 [`FrameSink`] 按需拉取最新一帧；
//! - 协议状态机全部在 `red_cell_common::screen` 里，agent 与 master 共用同一份实现，
//!   避免两侧对包头、FEC 参数、重组规则的理解分叉。
//!
//! 线程模型：单任务事件循环。所有 agent 共用一个 socket，每拍推进各自通道后最多
//! 睡眠 `1 ms ..= 1 s`：既不会忙等，也不会错过 30 ms 的 FEC 解码时限。
//! 主循环自身不等待网络发送或密钥查询：发包走非阻塞 `try_send_to`，首次出现的
//! agent 由后台任务查密钥，查回后经 channel 送回主循环补建通道。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md`。

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use red_cell_common::demon::{ScreenFrame, ScreenFrameFlags};
use red_cell_common::screen::channel::{
    ChannelAction, SCREEN_IDR_REQUEST_BACKOFF_US, SCREEN_IDR_REQUEST_MAX_ATTEMPTS, ScreenChannel,
};
use red_cell_common::screen::crypto::SCREEN_KEY_LEN;
use red_cell_common::screen::transport::{
    SCREEN_TRANSPORT_MAX_WAIT_US, SCREEN_UDP_RECV_BUFFER_LEN, ScreenClock, next_wait_us, poll_cycle,
};
use red_cell_common::screen::udp_header::ScreenUdpHeader;
use red_cell_common::transport::kcp::KcpSession;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::agents::AgentRegistry;
use crate::database::Database;
use crate::dispatch::DownloadTracker;
use crate::events::EventBus;
use crate::frame_sink::{FrameSink, ScreenUdpMetrics};
use crate::screen_udp_kcp_dispatch::{KCP_CHAN_RTT_PROBE, encode_kcp_v2_channel_message};
use crate::screen_udp_kcp_lane::{KCP_LANE_TICK_US, now_ms, try_take_kcp};
use crate::shutdown::ShutdownController;

/// 屏幕流 UDP 监听端口默认值。
///
/// 与 HTTP(S) 监听端口错开，防火墙只需要额外放行一条 UDP 规则。
pub const DEFAULT_SCREEN_UDP_PORT: u16 = 2601;

/// 屏幕流 UDP 端点公告快照，供 `/api/v1/health` 原样转给 master。
///
/// 字段含义见 [`screen_udp_endpoint`] 的说明：master 拿到这份快照后，
/// 用 `host`（可能为空串）+ `port` 拼出推流地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenUdpEndpoint {
    /// 屏幕流 UDP 端口；绑定端口配 0 时这里是系统分配的真实端口。
    pub port: u16,
    /// 对外公告主机；空串表示 master 复用当前 HTTP(S) 连接的主机名。
    pub host: String,
}

/// 进程级端点公告：一个 teamserver 进程只跑一条屏幕流 UDP 监听，
/// 因此端点信息是进程级配置，不需要在每个 `TeamserverState` 构造点重复填写。
struct ScreenUdpAdvertisement {
    /// 当前公告端口（原子读写：启动时配置值，绑定成功后可能被真实端口覆盖）。
    port: AtomicU16,
    /// 对外公告主机，构造后不再变化；空串语义见 [`ScreenUdpEndpoint::host`]。
    host: String,
}

/// 端点公告的进程级单例；`OnceLock` 保证并发初始化只成功一次。
static SCREEN_UDP_ADVERTISEMENT: OnceLock<ScreenUdpAdvertisement> = OnceLock::new();

/// 登记屏幕流 UDP 端点公告（启动时调用一次）。
///
/// 重复调用会被忽略：进程内以第一次登记的配置为准，避免运行期被
/// 其它调用方意外改写。端口配 0 时先记 0，绑定成功后再用
/// [`set_screen_udp_advertised_port`] 回写真实端口。
pub fn init_screen_udp_advertisement(port: u16, host: String) {
    // 忽略 `set` 的返回值是有意为之：重复初始化不视为错误。
    let _ =
        SCREEN_UDP_ADVERTISEMENT.set(ScreenUdpAdvertisement { port: AtomicU16::new(port), host });
}

/// 绑定成功后回写真实监听端口（仅在启动时配置了 0 端口时才有实际差异）。
///
/// 未初始化时静默忽略：单元测试等不启动 UDP 的模式
/// 不需要先登记公告。
pub fn set_screen_udp_advertised_port(port: u16) {
    if let Some(advertisement) = SCREEN_UDP_ADVERTISEMENT.get() {
        advertisement.port.store(port, Ordering::Relaxed);
    }
}

/// 读取当前屏幕流 UDP 端点公告。
///
/// 未初始化时返回默认端口 + 空主机，与改造前「固定 2601、不公告主机」等价，
/// 保证旧客户端拿到的语义不变。
#[must_use]
pub fn screen_udp_endpoint() -> ScreenUdpEndpoint {
    match SCREEN_UDP_ADVERTISEMENT.get() {
        Some(advertisement) => ScreenUdpEndpoint {
            port: advertisement.port.load(Ordering::Relaxed),
            host: advertisement.host.clone(),
        },
        None => ScreenUdpEndpoint { port: DEFAULT_SCREEN_UDP_PORT, host: String::new() },
    }
}

/// 同时跟踪的 agent 数量上限。
///
/// 个人/小队规模远用不到这么多；设上限只为了避免异常流量把 `HashMap`
/// 撑爆内存。超过上限后新 agent 的包直接丢弃并记日志，已有通道不受影响。
pub const SCREEN_UDP_MAX_TRACKED_AGENTS: usize = 256;

/// 通道空闲多久后释放，单位微秒（60 秒）。
///
/// 心跳间隔是 10 秒、判死阈值是 30 秒，再给 3 个心跳周期的余量：
/// 一个真正下线的 agent 一分钟后就会让出槽位，重新上线时重新建通道即可。
const SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US: u64 = 60_000_000;

/// KCP RTT 静默探针发送周期，单位微秒（3 秒）。
///
/// 每 3 秒发 1 字节探针触发对端 KCP ACK，保证即使未开启键鼠控制也能实时显示 UDP 延迟。
const SCREEN_UDP_RTT_PROBE_INTERVAL_US: u64 = 3_000_000;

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

/// 会话密钥来源。
///
/// 抽成 trait 是为了让单元测试可以注入固定密钥，不必起数据库和 agent 注册表。
///
/// 返回 `impl Future + Send` 而不是直接写 `async fn`，是为了避开
/// `async_fn_in_trait` 对 auto trait 边界的推断限制：调用方拿到的 future
/// 明确带 `Send`，可以安全地跨 `tokio::spawn` 的 await 点。
pub trait ScreenSessionKeySource: Send + Sync {
    /// 取指定 agent 的 32 字节会话密钥；拿不到就返回 `None`。
    fn session_key(&self, agent_id: u32) -> impl Future<Output = Option<Vec<u8>>> + Send;
}

/// 屏幕 UDP 事件循环使用的单调时钟。
///
/// 生产路径永远走 [`ScreenClock`]（基于 `Instant`）。抽成 trait 只是为了让
/// 集成测试能注入可手动推进的时钟，从而在毫秒级跑完「静默 30 秒判死」这类
/// 场景，而不必真的等待。该接口不改变任何协议行为。
#[doc(hidden)]
pub trait ScreenUdpClock: Send + Sync {
    /// 读取当前单调微秒数；只要求同一进程内单调不减。
    fn now_us(&self) -> u64;
}

impl ScreenUdpClock for ScreenClock {
    fn now_us(&self) -> u64 {
        // 显式标注类型，避免与 trait 方法同名造成递归调用。
        ScreenClock::now_us(self)
    }
}

/// 生产环境的密钥来源：先查 ECDH 会话表，再回退到 agent 注册表里的 AES key。
#[derive(Clone)]
pub struct RegistryScreenKeys {
    /// 数据库句柄，用来读 `ts_ecdh_sessions` 里的会话密钥。
    database: Database,
    /// agent 注册表句柄，用来读握手阶段写入的 AES key。
    registry: AgentRegistry,
}

impl RegistryScreenKeys {
    /// 用运行时已有的两个句柄构造密钥源。
    #[must_use]
    pub fn new(database: Database, registry: AgentRegistry) -> Self {
        Self { database, registry }
    }

    /// 解析密钥：ECDH 优先，注册表回退。
    async fn resolve(&self, agent_id: u32) -> Option<Vec<u8>> {
        match self.database.ecdh().get_session_key_by_agent_id(agent_id).await {
            // ECDH 会话密钥就是 Demon 主会话真正使用的密钥，优先级最高。
            Ok(Some(key)) => return Some(key.to_vec()),
            Ok(None) => {}
            Err(error) => {
                debug!(%agent_id, %error, "screen udp ecdh session key lookup failed");
            }
        }

        // 不走 ECDH 的旧握手只会把 AES key 写进注册表，这里做兼容回退。
        match self.registry.encryption(agent_id).await {
            Ok(info) => {
                let key = info.aes_key.to_vec();
                if key.len() == SCREEN_KEY_LEN {
                    Some(key)
                } else {
                    // 长度不对就不要硬用：HKDF 会拒绝非 32 字节输入，
                    // 提前在这里挡掉能给出更准确的日志。
                    warn!(
                        agent_id,
                        expected = SCREEN_KEY_LEN,
                        actual = key.len(),
                        "screen udp session key has unexpected length"
                    );
                    None
                }
            }
            Err(error) => {
                debug!(%agent_id, %error, "screen udp agent encryption lookup failed");
                None
            }
        }
    }
}

impl ScreenSessionKeySource for RegistryScreenKeys {
    // 刻意不写成 sync fn：trait 里的 sync fn 不保证 future 带 Send，	okio::spawn 那边会编译不过。
    #[allow(clippy::manual_async_fn)]
    fn session_key(&self, agent_id: u32) -> impl Future<Output = Option<Vec<u8>>> + Send {
        async move { self.resolve(agent_id).await }
    }
}

/// 一个 agent 的 UDP 会话状态。
struct AgentUdpEntry {
    /// 该 agent 的屏幕通道状态机：解密、FEC、重组、NACK、保活全在里面。
    channel: ScreenChannel,
    /// 最近一次收到该 agent 数据报的源地址；回发 NACK / IDR / 重传都发往这里。
    peer: SocketAddr,
    /// 最近一次收到该 agent 任何数据报的本地单调时刻，单位微秒。
    last_seen_us: u64,
    /// 已经成功发出的 IDR 请求次数；到上限后交给上层降码率，本层不再追问。
    idr_attempts: u32,
    /// 下一次允许发 IDR 请求的时刻，单位微秒；`0` 表示没有退避。
    idr_backoff_until_us: u64,
    /// 该 agent 的会话密钥，供服务端主动下发 KCP 实时消息时按需初始化 KCP 会话。
    session_key: Vec<u8>,
    /// 上一次向该 agent 发送静默 RTT 探针的单调微秒时刻；0 表示尚未发送。
    last_rtt_probe_us: u64,
    /// 该 agent 的 KCP 可靠流会话；收到第一个 KCP 段或首个下行消息后按需创建。
    ///
    /// `None` 表示这条 agent 目前只跑屏幕 lane。KCP 段头里没有 `agent_id`，
    /// 只能按 `peer` 反查到这里，所以会话总是挂在屏幕 lane 注册过的条目上。
    kcp: Option<KcpSession>,
    /// KCP 的待发数据报（ACK / 窗口通告 / 重传段）。
    ///
    /// 入站处理函数拿不到 socket，只能先把回包攒起来；主循环每拍统一抽干
    /// 这里再发出去，避免为了一条 lane 改掉 `handle_datagram` 的签名。
    kcp_outbox: Vec<Vec<u8>>,
}

/// 首次出现的 agent：后台查密钥期间暂存的首个数据报。
struct PendingFirstDatagram {
    /// 触发后台密钥查询的数据报原文；密钥返回后用它建立通道并喂给状态机。
    datagram: Vec<u8>,
    /// 该数据报的来源地址；后续 NACK / IDR 回发都发往这里。
    peer: SocketAddr,
    /// 该数据报到达的单调微秒时刻，用作新建通道的保活起点。
    arrived_us: u64,
}

/// 后台密钥查询完成后经 channel 送回主循环的结果。
///
/// 元组含义：`agent_id` 与查到的会话密钥（未查到为 `None`）。
type KeyLookupOutcome = (u32, Option<Vec<u8>>);

/// KCP 数据面上下文：与 dispatcher 共用同一份事件总线、下载表与落库入口。
///
/// 2515（文件下载分段）/ 2530（文件传输）/ 2560（内存文件）/ 2600（输入回执）
/// 的原生 handler 需要 `EventBus` 广播回执、需要 `DownloadTracker` 把 `List`
/// 回执对上 operator 下发时登记的那条下载，还需要 `AgentRegistry` 与
/// `Database` 把下载结果补齐会话上下文后落库。屏幕 UDP 线程与 listener 线程
/// 同进程，直接持有克隆即可，不经过任何 RPC。
#[derive(Clone)]
pub struct KcpDataPlane {
    /// 进程内事件总线，与 listener 共用。
    pub events: EventBus,
    /// 活动下载表，按 `agent_id + file_id` 匹配 operator 下发时登记的那条。
    pub downloads: DownloadTracker,
    /// agent 注册表：下载回调按 agent 补齐会话上下文（主机名、内网地址等）。
    pub registry: AgentRegistry,
    /// 主数据库：下载分片落库、传输历史行与终态更新都走这里。
    pub database: Database,
}

impl std::fmt::Debug for KcpDataPlane {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `AgentRegistry` 没有实现 `Debug`（内部是数据库仓库加多张锁表），
        // 这里打占位符，避免为了日志输出给注册表硬加派生。
        formatter
            .debug_struct("KcpDataPlane")
            .field("events", &self.events)
            .field("downloads", &self.downloads)
            .field("registry", &"<registry>")
            .field("database", &self.database)
            .finish()
    }
}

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

fn is_recoverable_recv_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
    )
}

impl<S: ScreenSessionKeySource> ScreenUdpServer<S> {
    /// 绑定 UDP 地址并构造服务。
    ///
    /// 只做 `bind`，不启动循环；调用方拿到实例后自行 `run().await`，
    /// 需要的话可以在 `bind` 之后读 `local_addr` 处理端口 0 的测试场景。
    pub async fn bind(addr: SocketAddr, keys: S, shutdown: ShutdownController) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr).await?;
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
                    let session = entry
                        .kcp
                        .get_or_insert_with(|| KcpSession::from_session_id(&entry.session_key));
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
                    let session = entry
                        .kcp
                        .get_or_insert_with(|| KcpSession::from_session_id(&entry.session_key));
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
                let rtt_ms = entry.kcp.as_ref().map(KcpSession::srtt_ms).filter(|&ms| ms > 0);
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
fn prune_idle_entries(entries: &mut HashMap<u32, AgentUdpEntry>, hub: &FrameSink, now_us: u64) {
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

/// 一条待派发的 KCP 完整消息：`agent_id` + 重组后的原始消息体。
type KcpDispatchItem = (u32, Vec<u8>);

/// KCP 派发队列容量。
///
/// 队列只吸收「一道数据报里重组出的多条消息」这种突发；1024 条远大于单包
/// 可能携带的消息数。队列满时丢新消息：回执丢了下一次传输会重来，主循环
/// 不能为了等一次落库停摆。
const KCP_DISPATCH_QUEUE_CAPACITY: usize = 1024;

/// 停机时等待派发队列排空的上限。
const KCP_DISPATCH_SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

/// 单次事件循环唤醒后批量抽干的 UDP 数据报上限。
///
/// 60 fps 下单帧 P 帧约 13 片、I 帧约 125 片；每次 `recv_from` 唤醒后顺手用
/// `try_recv_from` 最多连收 64 片，避免每片都重跑 `poll_cycle` 与 `tokio::select!` 定时器分配，
/// 同时把单次批处理控制在几十微秒内不饿死停机与定时任务。
const SCREEN_UDP_RECV_BATCH_MAX: usize = 64;

/// 单写者消费 KCP 派发队列。
///
/// 必须只有一个消费者，且串行 `await` 每条派发：同一 agent 的下载 chunk 与
/// close 回调在队列里保持到达顺序，换成 `tokio::spawn` 会打乱写入次序。
async fn dispatch_kcp_worker(plane: KcpDataPlane, mut receiver: mpsc::Receiver<KcpDispatchItem>) {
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
async fn ingest_datagram<S: ScreenSessionKeySource + 'static>(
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
fn defer_unknown_agent_datagram<S: ScreenSessionKeySource + 'static>(
    entries: &HashMap<u32, AgentUdpEntry>,
    pending_lookups: &mut HashMap<u32, PendingFirstDatagram>,
    keys: &Arc<S>,
    key_ready_tx: &mpsc::Sender<KeyLookupOutcome>,
    datagram: &[u8],
    peer: SocketAddr,
    now_us: u64,
) -> bool {
    // KCP lane 必须由 `handle_kcp_datagram` 按 peer 反查条目，不能在这里建通道。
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
        let key = keys.session_key(agent_id).await;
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
fn establish_entry(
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
async fn handle_datagram<S: ScreenSessionKeySource>(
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
        handle_kcp_datagram(entries, keys, kcp_tx, packet, peer, now_us).await;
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
/// KCP 段头只有 `conv`（由会话密钥派生），没有 `agent_id`，所以先线性扫描
/// 表、按源地址反查出 agent（上限 256 条，成本可以忽略）。会话按需创建，
/// 收到的段直接喂给状态机，回包暂存在 `kcp_outbox` 里等主循环发出去。
async fn handle_kcp_datagram<S: ScreenSessionKeySource>(
    entries: &mut HashMap<u32, AgentUdpEntry>,
    keys: &S,
    kcp_tx: Option<&mpsc::Sender<KcpDispatchItem>>,
    packet: &[u8],
    peer: SocketAddr,
    now_us: u64,
) {
    let target = entries.iter().find(|(_, entry)| entry.peer == peer).map(|(id, _)| *id);
    let Some(agent_id) = target else {
        // 屏幕 lane 还没见过这个地址。KCP 里没有 agent_id，无法冷启动建会话，
        // 只能丢弃，等 agent 的屏幕保活包先把条目注册进表。
        debug!(%peer, "kcp lane datagram from unknown peer; waiting for screen-lane announce");
        return;
    };

    if entries.get(&agent_id).is_some_and(|entry| entry.kcp.is_none()) {
        // 建通道时已把会话密钥缓存在条目里，优先直接复用，避免每个 agent 的
        // 首个 KCP 段都在主循环里 await 一次数据库查询；只有密钥为空时才回退密钥源。
        let stored_key =
            entries.get(&agent_id).map(|entry| entry.session_key.clone()).unwrap_or_default();
        let key = if stored_key.is_empty() {
            let Some(key) = keys.session_key(agent_id).await else {
                debug!(%agent_id, %peer, "kcp lane session key unavailable; datagram dropped");
                return;
            };
            key
        } else {
            stored_key
        };
        let session = KcpSession::from_session_id(&key);
        info!(%agent_id, %peer, conv = session.conv(), "kcp lane session established");
        if let Some(entry) = entries.get_mut(&agent_id) {
            entry.kcp = Some(session);
        }
    }

    if let Some(entry) = entries.get_mut(&agent_id) {
        // NAT 重绑定后源地址会变：以最新地址为准，回包也发回这里。
        entry.peer = peer;
        // KCP 包同样算该 agent 活着：否则纯文件传输期间屏幕通道 60 秒没包就
        // 会被当作空闲会话回收，下一次传输又要重新等保活把条目注册回来。
        entry.last_seen_us = now_us;
        // 先喂段；仅在派发队列有空位时才调 `session.recv()`（C3）：
        // 队列满时把消息留在 KCP 接收缓冲里，让 KCP 接收窗口自然收紧施加背压，
        // 绝不先抽干再 `try_send` 静默丢弃已 ACK 的下载块。
        if let Some(session) = entry.kcp.as_mut() {
            let replies = session.on_datagram(packet, now_ms(now_us));
            entry.kcp_outbox.extend(replies);
            drain_kcp_to_queue(agent_id, session, kcp_tx);
        }
    }
}

/// 在派发队列有空位时把 KCP 已重组好的完整消息送入单写者 worker 队列（C3）。
///
/// - 队列满（`capacity() == 0`）时立即停手，消息保留在 `KcpSession` 接收队列中，
///   由 KCP 窗口通告向对端施加自然背压，待 worker 消费释放空位后在下一拍继续抽出；
/// - 未配置数据面（`kcp_tx` 为 `None`）时仅在实际有消息被丢弃时记一条告警，避免空告警刷屏。
fn drain_kcp_to_queue(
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

/// 处理通道状态机产出的单个事件。
fn handle_action(entry: &mut AgentUdpEntry, action: ChannelAction, hub: &FrameSink, now_us: u64) {
    let agent_id = entry.channel.agent_id();
    match action {
        ChannelAction::Frame { frame_seq, is_idr, encoder_hardware, bytes } => {
            // UDP 头里没有采集时间戳（见 PLAN-SMARTLINK-V1 的已知限制），
            // 这里只能填 0；端到端延迟统计要等协议头扩展后才能补齐。
            let base_flags =
                if is_idr { ScreenFrameFlags::keyframe() } else { ScreenFrameFlags::default() };
            let flags = match encoder_hardware {
                Some(hardware) => base_flags.with_encoder(hardware),
                None => base_flags,
            };
            let frame = ScreenFrame {
                frame_seq,
                capture_ts_us: 0,
                flags,
                // 通道已经完成 FEC + 分片重组，交给 hub 的是完整一帧。
                fragment_index: 0,
                fragment_total: 1,
                payload: bytes,
            };
            hub.ingest(agent_id, frame);
            // 画面已经恢复，IDR 请求的节流状态可以清零。
            entry.idr_attempts = 0;
            entry.idr_backoff_until_us = 0;
        }
        ChannelAction::FrameDropped { frame_seq, missing } => {
            warn!(%agent_id, frame_seq, missing, "screen frame dropped; considering IDR request");

            // 节流：还在 200 ms 退避窗口内，或已经连续追问 3 次，
            // 都不再发新请求——继续追问只会在链路上堆过期包。
            if now_us < entry.idr_backoff_until_us
                || entry.idr_attempts >= SCREEN_IDR_REQUEST_MAX_ATTEMPTS
            {
                debug!(
                    %agent_id,
                    frame_seq,
                    attempts = entry.idr_attempts,
                    "screen idr request suppressed by backoff or attempt limit"
                );
                return;
            }

            // 关键一步：`send_idr_request` 以「下一帧序号」为目标并做同帧去重，
            // 而 teamserver 从不 `send_frame`，`next_send_seq` 恒为 0。
            // 不先 reset，第二次以后永远返回 false，画面就再也恢复不了。
            entry.channel.reset(now_us);
            match entry.channel.send_idr_request(now_us) {
                Ok(true) => {
                    entry.idr_attempts = entry.idr_attempts.saturating_add(1);
                    entry.idr_backoff_until_us =
                        now_us.saturating_add(SCREEN_IDR_REQUEST_BACKOFF_US);
                    info!(
                        %agent_id,
                        frame_seq,
                        attempts = entry.idr_attempts,
                        "screen idr request queued"
                    );
                }
                Ok(false) => {
                    debug!(%agent_id, frame_seq, "screen idr request refused by channel state");
                }
                Err(error) => {
                    warn!(%agent_id, %frame_seq, %error, "screen idr request failed");
                }
            }
        }
        ChannelAction::IdrRequested { suggested_seq } => {
            // 对端要求关键帧：teamserver 只是转发方，真正的编码侧收到
            // 这条日志后要保证下一帧是 IDR。
            info!(%agent_id, suggested_seq, "peer requested an idr keyframe");
        }
        ChannelAction::PeerDead => {
            warn!(%agent_id, "screen udp peer considered dead; channel reset");
            // 清掉旧流状态：对端重启后从 0 开始，保留旧状态只会全判陈旧。
            entry.channel.reset(now_us);
            entry.idr_attempts = 0;
            entry.idr_backoff_until_us = 0;
            hub.reset(agent_id);
        }
        ChannelAction::ProtocolError { error } => {
            // 可恢复错误：记日志但不终止会话，靠 NACK / IDR 自愈。
            warn!(%agent_id, ?error, "screen udp protocol error");
        }
    }
}

/// 消费操作员经 REST `POST /api/v1/screen/{id}/keyframe` 登记的关键帧请求。
///
/// 返回 `true` 表示已把 IDR 请求排进该通道的发件箱。拉取端点只登记内存
/// 状态，真正的协议动作放在 UDP 循环里做：只有这里持有可变的通道句柄，
/// 才能安全地重置状态并向发件箱入队。
///
/// 边界语义：登记请求时该 agent 可能还没有 UDP 通道，请求会留在
/// [`FrameSink`] 里等通道建立后的下一拍被取走（最长
/// `SCREEN_KEYFRAME_REQUEST_TTL_US`）；`forget_agent` 或 TTL 到期会清除。
#[must_use]
fn consume_operator_idr_request(entry: &mut AgentUdpEntry, hub: &FrameSink, now_us: u64) -> bool {
    let agent_id = entry.channel.agent_id();
    if !hub.take_keyframe_request(agent_id) {
        return false;
    }

    // 与丢帧恢复路径同样的坑：`send_idr_request` 以「下一帧序号」为目标
    // 并做同帧去重，而 teamserver 从不 `send_frame`，`next_send_seq` 恒
    // 为 0。不先 reset，第二次操作员请求起就永远返回 false。
    // 重置会清空在途分片与发件箱：操作员主动要新关键帧，旧内容被 IDR
    // 取代是预期行为，且此刻本拍的自动 outgoing 已经发完。
    entry.channel.reset(now_us);
    match entry.channel.send_idr_request(now_us) {
        Ok(true) => {
            // 操作员显式请求代表人工意图，重置自动恢复的追问计数，
            // 让后续丢帧仍可重新走满一轮退避；通道自身的 200 ms 退避
            // 仍是最终闸门。
            entry.idr_attempts = 0;
            entry.idr_backoff_until_us = 0;
            info!(%agent_id, "operator idr request queued");
            true
        }
        Ok(false) => {
            debug!(%agent_id, "operator idr request refused by channel state");
            false
        }
        Err(error) => {
            warn!(%agent_id, %error, "operator idr request failed");
            false
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use red_cell_common::screen::reassembly::{
        SCREEN_FRAME_DECODE_DEADLINE_US, SCREEN_FRAME_DROP_TIMEOUT_US,
    };
    use red_cell_common::screen::udp_header::ScreenUdpDatagramType;
    use red_cell_common::transport::TRANSPORT_LANE_KCP;
    use red_cell_common::transport::kcp::{KCP_RCV_WND, KcpCommand, KcpSegment, derive_conv};

    /// 测试 agent 编号，取一个不会和「表满」测试里的 1..=256 撞上的值。
    const AGENT_ID: u32 = 0x0042_7A11;

    /// 通道起点，取非零值避免「初值 0 恰好通过」。
    const T0_US: u64 = 1_000_000;

    /// 32 字节测试密钥；不追求随机性，只要是 32 字节就能派生屏幕子密钥。
    const TEST_KEY: [u8; 32] = [0x5A; 32];

    /// P 帧测试载荷长度，单位字节。2048 字节对应 RS(11,2) 的 13 个分片。
    const P_FRAME_LEN: usize = 2_048;

    /// 固定映射的密钥源。
    struct FixedKeys(HashMap<u32, Vec<u8>>);

    impl ScreenSessionKeySource for FixedKeys {
        fn session_key(&self, agent_id: u32) -> impl Future<Output = Option<Vec<u8>>> + Send {
            let key = self.0.get(&agent_id).cloned();
            async move { key }
        }
    }

    /// 对端地址；同一测试内固定不变。
    fn peer() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 51_000))
    }

    /// 构造只包含一个 agent 的密钥源。
    fn keys_for(agent_id: u32, key: &[u8]) -> FixedKeys {
        let mut map = HashMap::new();
        map.insert(agent_id, key.to_vec());
        FixedKeys(map)
    }

    /// 用发送端通道编码一帧，取走全部分片数据报。
    fn p_frame_datagrams(agent_id: u32, payload: &[u8], now_us: u64) -> Vec<Vec<u8>> {
        let mut sender = ScreenChannel::new(agent_id, &TEST_KEY, now_us).unwrap();
        sender.send_frame(payload, false, now_us).unwrap();
        sender.poll_outgoing()
    }

    /// 读数据报头里的类型字段。
    fn datagram_type(datagram: &[u8]) -> ScreenUdpDatagramType {
        let (header, _) = ScreenUdpHeader::parse(datagram).unwrap();
        header.datagram_type
    }

    /// 构造一个只用于测试的通道条目。
    fn new_entry(agent_id: u32, now_us: u64) -> AgentUdpEntry {
        AgentUdpEntry {
            channel: ScreenChannel::new(agent_id, &TEST_KEY, now_us).unwrap(),
            peer: peer(),
            last_seen_us: now_us,
            idr_attempts: 0,
            idr_backoff_until_us: 0,
            session_key: TEST_KEY.to_vec(),
            last_rtt_probe_us: 0,
            kcp: None,
            kcp_outbox: Vec::new(),
        }
    }

    /// 生成可重复的测试载荷。
    fn test_payload(len: usize) -> Vec<u8> {
        (0..len).map(|index| u8::try_from(index % 251).unwrap()).collect()
    }

    /// Windows 上对端关停 UDP 后，`recv_from` 会返回 `WSAECONNRESET`；
    /// 这类错误必须判定为可恢复，否则整条 UDP 中继会退出、全员退回 TCP 回调。
    #[test]
    fn connection_reset_is_recoverable() {
        // Windows 的 10054（对端端口已关）映射。
        assert!(is_recoverable_recv_error(&io::Error::from(io::ErrorKind::ConnectionReset)));
        // Linux 上 ICMP 端口不可达的等价映射。
        assert!(is_recoverable_recv_error(&io::Error::from(io::ErrorKind::ConnectionRefused)));
        // 网络短暂不可达。
        assert!(is_recoverable_recv_error(&io::Error::from(io::ErrorKind::HostUnreachable)));
        // 真正的本地故障仍然致命，不能被静默吞掉。
        assert!(!is_recoverable_recv_error(&io::Error::from(io::ErrorKind::PermissionDenied)));
        assert!(!is_recoverable_recv_error(&io::Error::from(io::ErrorKind::InvalidInput)));
    }

    #[tokio::test]
    async fn p_frame_datagrams_land_in_sink() {
        let payload = test_payload(P_FRAME_LEN);
        let datagrams = p_frame_datagrams(AGENT_ID, &payload, T0_US);
        assert_eq!(datagrams.len(), 4, "2048 字节 P 帧应切成紧凑 RS(2,2) 的 4 片");

        let hub = FrameSink::new();
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let mut entries = HashMap::new();

        for datagram in &datagrams {
            handle_datagram(&mut entries, &keys, &hub, None, datagram, peer(), T0_US).await;
        }

        assert_eq!(entries.len(), 1, "首次收到该 agent 的数据报后应建立通道");
        // 帧槽是拉取式：重组完成后最新一帧直接可读，不需要订阅者。
        let received = hub.latest(AGENT_ID).expect("P 帧应写入快照槽");
        assert_eq!(received.frame_seq, 0);
        assert_eq!(received.payload, payload);
        assert!(!received.flags.is_keyframe(), "P 帧不能带关键帧标志");
        assert_eq!(received.fragment_index, 0);
        assert_eq!(received.fragment_total, 1);
    }

    #[tokio::test]
    async fn idr_frame_sets_keyframe_flag_in_sink() {
        let payload = test_payload(104);
        let mut sender = ScreenChannel::new(AGENT_ID, &TEST_KEY, T0_US).unwrap();
        sender.send_frame(&payload, true, T0_US).unwrap();
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), 3, "104 字节小 I 帧应切成紧凑 RS(1,2) 的 3 片");

        let hub = FrameSink::new();
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let mut entries = HashMap::new();

        for datagram in &datagrams {
            handle_datagram(&mut entries, &keys, &hub, None, datagram, peer(), T0_US).await;
        }

        let received = hub.latest(AGENT_ID).expect("IDR 帧应写入快照槽");
        assert!(received.flags.is_keyframe(), "IDR 帧必须带关键帧标志");
        assert_eq!(received.payload, payload);
    }

    #[tokio::test]
    async fn agent_table_full_rejects_new_agent() {
        let mut entries = HashMap::new();
        for index in 0..SCREEN_UDP_MAX_TRACKED_AGENTS {
            let agent_id = u32::try_from(index + 1).unwrap();
            entries.insert(agent_id, new_entry(agent_id, T0_US));
        }
        assert_eq!(entries.len(), SCREEN_UDP_MAX_TRACKED_AGENTS);

        let newcomer = AGENT_ID;
        assert!(!entries.contains_key(&newcomer));
        let datagrams = p_frame_datagrams(newcomer, &test_payload(256), T0_US);
        let keys = keys_for(newcomer, &TEST_KEY);
        let hub = FrameSink::new();

        handle_datagram(&mut entries, &keys, &hub, None, &datagrams[0], peer(), T0_US).await;

        assert_eq!(entries.len(), SCREEN_UDP_MAX_TRACKED_AGENTS, "表满时不能扩容");
        assert!(!entries.contains_key(&newcomer), "表满时新 agent 必须被拒");
    }

    #[tokio::test]
    async fn missing_session_key_drops_datagram_without_panic() {
        let keys = FixedKeys(HashMap::new());
        let hub = FrameSink::new();
        let mut entries = HashMap::new();
        let datagrams = p_frame_datagrams(AGENT_ID, &test_payload(64), T0_US);

        for datagram in &datagrams {
            handle_datagram(&mut entries, &keys, &hub, None, datagram, peer(), T0_US).await;
        }

        assert!(entries.is_empty(), "没有密钥时不应建立通道");
    }

    #[test]
    fn idr_requests_respect_backoff_and_attempt_limit() {
        let hub = FrameSink::new();
        let mut entry = new_entry(AGENT_ID, T0_US);

        // 第一次丢帧：立即发一次 IDR。
        handle_action(
            &mut entry,
            ChannelAction::FrameDropped { frame_seq: 3, missing: 2 },
            &hub,
            T0_US,
        );
        let first = entry.channel.poll_outgoing();
        assert_eq!(first.len(), 1, "首次丢帧应产生一条 IDR 请求");
        assert_eq!(datagram_type(&first[0]), ScreenUdpDatagramType::IdrRequest);
        assert_eq!(entry.idr_attempts, 1);

        // 退避窗口内再丢一帧：不追问。
        handle_action(
            &mut entry,
            ChannelAction::FrameDropped { frame_seq: 4, missing: 1 },
            &hub,
            T0_US + 1_000,
        );
        assert!(entry.channel.poll_outgoing().is_empty(), "200 ms 退避窗口内不得追问");
        assert_eq!(entry.idr_attempts, 1);

        // 退避结束后再丢一帧：允许第二次追问。
        let after_backoff = T0_US + SCREEN_IDR_REQUEST_BACKOFF_US + 1;
        handle_action(
            &mut entry,
            ChannelAction::FrameDropped { frame_seq: 5, missing: 1 },
            &hub,
            after_backoff,
        );
        let second = entry.channel.poll_outgoing();
        assert_eq!(second.len(), 1, "退避结束后应允许再次追问");
        assert_eq!(datagram_type(&second[0]), ScreenUdpDatagramType::IdrRequest);
        assert_eq!(entry.idr_attempts, 2);
    }

    #[test]
    fn recovered_frame_clears_idr_attempts() {
        let hub = FrameSink::new();
        let mut entry = new_entry(AGENT_ID, T0_US);
        entry.idr_attempts = 2;
        entry.idr_backoff_until_us = T0_US + SCREEN_IDR_REQUEST_BACKOFF_US;

        handle_action(
            &mut entry,
            ChannelAction::Frame {
                frame_seq: 9,
                is_idr: false,
                encoder_hardware: None,
                bytes: test_payload(32),
            },
            &hub,
            T0_US,
        );

        assert_eq!(entry.idr_attempts, 0, "收到有效帧后应清零追问计数");
        assert_eq!(entry.idr_backoff_until_us, 0, "收到有效帧后应解除退避");
    }

    #[tokio::test]
    async fn dropped_frame_triggers_idr_request() {
        let payload = test_payload(P_FRAME_LEN);
        let mut datagrams = p_frame_datagrams(AGENT_ID, &payload, T0_US);

        // 仅保留第 0 片：2048 B P 帧采用紧凑 RS(2,2)（4 片），只到 1 片不足以还原
        // 2 个数据片，FEC 救不回来，必须触发 NACK 与超时后的 IDR 请求。
        datagrams.retain(|datagram| {
            let (header, _) = ScreenUdpHeader::parse(datagram).unwrap();
            header.frag_idx == 0
        });
        assert_eq!(datagrams.len(), 1);

        let hub = FrameSink::new();
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let mut entries = HashMap::new();
        for datagram in &datagrams {
            handle_datagram(&mut entries, &keys, &hub, None, datagram, peer(), T0_US).await;
        }

        let entry = entries.get_mut(&AGENT_ID).unwrap();

        // 30 ms：FEC 解码失败，只应产生 NACK，不应报丢帧。
        let deadline_cycle =
            poll_cycle(&mut entry.channel, T0_US + SCREEN_FRAME_DECODE_DEADLINE_US);
        assert!(
            !deadline_cycle
                .actions
                .iter()
                .any(|action| matches!(action, ChannelAction::FrameDropped { .. })),
            "解码时限到点只发 NACK，200 ms 前不判丢帧"
        );

        // 200 ms：仍然缺片，报丢帧。
        let drop_at = T0_US + SCREEN_FRAME_DROP_TIMEOUT_US;
        let drop_cycle = poll_cycle(&mut entry.channel, drop_at);
        let dropped_seq = drop_cycle
            .actions
            .iter()
            .find_map(|action| match action {
                ChannelAction::FrameDropped { frame_seq, .. } => Some(*frame_seq),
                _ => None,
            })
            .expect("200 ms 后必须报丢帧");
        assert_eq!(dropped_seq, 0);

        for action in drop_cycle.actions {
            handle_action(entry, action, &hub, drop_at);
        }

        let outgoing = entry.channel.poll_outgoing();
        assert!(
            outgoing
                .iter()
                .any(|datagram| datagram_type(datagram) == ScreenUdpDatagramType::IdrRequest),
            "丢帧后必须向对端请求关键帧"
        );
        assert_eq!(entry.idr_attempts, 1);
    }

    #[test]
    fn silent_peer_reports_dead_after_timeout() {
        let hub = FrameSink::new();
        let mut entry = new_entry(AGENT_ID, T0_US);

        let cycle = poll_cycle(&mut entry.channel, T0_US + 30_000_001);
        assert!(
            cycle.actions.iter().any(|action| matches!(action, ChannelAction::PeerDead)),
            "30 秒静默后必须报对端死亡"
        );

        handle_action(&mut entry, ChannelAction::PeerDead, &hub, T0_US + 30_000_001);
        assert_eq!(entry.idr_attempts, 0, "判死后应重置追问计数");
        assert_eq!(entry.idr_backoff_until_us, 0, "判死后应解除退避");
    }

    #[test]
    fn idle_entries_are_pruned() {
        let hub = FrameSink::new();
        let mut entries = HashMap::new();
        let alive = AGENT_ID;
        let stale = AGENT_ID + 1;
        entries.insert(alive, new_entry(alive, T0_US + SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US));
        entries.insert(stale, new_entry(stale, T0_US));

        prune_idle_entries(&mut entries, &hub, T0_US + SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US);

        assert!(entries.contains_key(&alive), "仍在活跃窗口内的通道不能释放");
        assert!(!entries.contains_key(&stale), "超时通道必须释放");
    }

    /// 操作员登记的关键帧请求由 UDP 循环取走，并真正排出一个 IDR 数据报。
    #[test]
    fn operator_keyframe_request_is_forwarded_as_idr_request() {
        let hub = FrameSink::new();
        let mut entry = new_entry(AGENT_ID, T0_US);

        // 未登记时不能凭空发请求。
        assert!(!consume_operator_idr_request(&mut entry, &hub, T0_US));
        assert!(entry.channel.poll_outgoing().is_empty());

        hub.request_keyframe(AGENT_ID);
        assert!(
            consume_operator_idr_request(&mut entry, &hub, T0_US),
            "登记后应把 IDR 请求排进发件箱"
        );
        let outgoing = entry.channel.poll_outgoing();
        assert_eq!(outgoing.len(), 1, "一次操作员请求只应产生一个 IDR 数据报");
        assert_eq!(datagram_type(&outgoing[0]), ScreenUdpDatagramType::IdrRequest);

        // 同一请求已被消费，下一拍不能重复发。
        assert!(!consume_operator_idr_request(&mut entry, &hub, T0_US));
        assert!(entry.channel.poll_outgoing().is_empty());
    }

    /// 操作员请求不受自动丢帧恢复的次数上限与退避窗口限制。
    #[test]
    fn operator_keyframe_request_bypasses_auto_recovery_throttle() {
        let hub = FrameSink::new();
        let mut entry = new_entry(AGENT_ID, T0_US);
        entry.idr_attempts = SCREEN_IDR_REQUEST_MAX_ATTEMPTS;
        entry.idr_backoff_until_us = T0_US + SCREEN_IDR_REQUEST_BACKOFF_US;

        hub.request_keyframe(AGENT_ID);
        assert!(
            consume_operator_idr_request(&mut entry, &hub, T0_US),
            "操作员显式请求应绕过自动恢复的节流"
        );
        let outgoing = entry.channel.poll_outgoing();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(datagram_type(&outgoing[0]), ScreenUdpDatagramType::IdrRequest);
        assert_eq!(entry.idr_attempts, 0, "操作员请求后应重置自动追问计数");
        assert_eq!(entry.idr_backoff_until_us, 0, "操作员请求后应解除自动退避");
    }

    /// 组一个带通道标识的 KCP 数据报。
    ///
    /// conv 必须与 `KcpSession::from_session_id(&TEST_KEY)` 派生出的值一致，
    /// 否则会话把它当别的连接静默丢掉，测试会误判成「没接线」。
    fn kcp_datagram(cmd: KcpCommand, sn: u32, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![TRANSPORT_LANE_KCP];
        let segment = KcpSegment {
            conv: derive_conv(&TEST_KEY),
            cmd,
            frg: 0,
            wnd: KCP_RCV_WND,
            ts: 0,
            sn,
            una: 0,
        };
        segment.encode(payload, &mut bytes).unwrap();
        bytes
    }

    /// 屏幕 lane 注册过的 peer 发来 KCP 段：按 peer 建会话、回 ACK，并续命。
    #[tokio::test]
    async fn kcp_push_establishes_lane_session_and_queues_ack() {
        let hub = FrameSink::new();
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let mut entries = HashMap::new();

        // KCP 段头里没有 agent_id，必须先由屏幕 lane 把这个 peer 注册进表。
        let screen = p_frame_datagrams(AGENT_ID, &test_payload(256), T0_US);
        handle_datagram(&mut entries, &keys, &hub, None, &screen[0], peer(), T0_US).await;
        assert!(entries.contains_key(&AGENT_ID));

        let later = T0_US + 5_000;
        let datagram = kcp_datagram(KcpCommand::Push, 0, b"file-chunk");
        handle_datagram(&mut entries, &keys, &hub, None, &datagram, peer(), later).await;

        let entry = entries.get_mut(&AGENT_ID).unwrap();
        let session = entry.kcp.as_ref().expect("KCP 段到达后应建立 lane 会话");
        assert_eq!(session.conv(), derive_conv(&TEST_KEY), "会话必须按屏幕密钥派生 conv");
        assert_eq!(entry.last_seen_us, later, "KCP 包也要给屏幕通道续命");
        assert!(!entry.kcp_outbox.is_empty(), "Push 段必须回 ACK");
        for reply in &entry.kcp_outbox {
            assert_eq!(
                reply.first().copied(),
                Some(TRANSPORT_LANE_KCP),
                "回包也必须带 KCP 通道标识"
            );
        }
    }

    /// 未知 peer 的 KCP 段反查不到 agent，直接丢弃、不建表项。
    #[tokio::test]
    async fn kcp_from_unknown_peer_is_dropped() {
        let hub = FrameSink::new();
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let mut entries = HashMap::new();
        let datagram = kcp_datagram(KcpCommand::Push, 0, b"orphan");
        handle_datagram(&mut entries, &keys, &hub, None, &datagram, peer(), T0_US).await;
        assert!(entries.is_empty(), "未知 peer 的 KCP 段不得凭空建表项");
    }

    /// 屏幕 IdrRequest 同样以 0x02 开头，必须留在屏幕 lane，不能建 KCP 会话。
    #[tokio::test]
    async fn screen_idr_request_is_not_swallowed_by_kcp_lane() {
        let hub = FrameSink::new();
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let mut entries = HashMap::new();
        let mut entry = new_entry(AGENT_ID, T0_US);
        handle_action(
            &mut entry,
            ChannelAction::FrameDropped { frame_seq: 1, missing: 1 },
            &hub,
            T0_US,
        );
        let outgoing = entry.channel.poll_outgoing();
        assert_eq!(outgoing.len(), 1, "丢帧后应产生一条 IDR 请求");
        let idr = outgoing.into_iter().next().unwrap();
        assert_eq!(datagram_type(&idr), ScreenUdpDatagramType::IdrRequest);
        entries.insert(AGENT_ID, entry);

        handle_datagram(&mut entries, &keys, &hub, None, &idr, peer(), T0_US).await;

        let entry = entries.get(&AGENT_ID).unwrap();
        assert!(entry.kcp.is_none(), "屏幕 IdrRequest 不得建立 KCP 会话");
        assert!(entry.kcp_outbox.is_empty(), "屏幕控制包不应产生 KCP 回包");
    }

    /// 取不到会话密钥时不建 KCP 会话，也不给通道续命。
    #[tokio::test]
    async fn kcp_without_session_key_does_not_create_session() {
        let keys = FixedKeys(HashMap::new());
        let hub = FrameSink::new();
        let mut entries = HashMap::new();
        // 条目缓存的密钥为空时才会回退到密钥源；这里同时让两者都取不到密钥。
        let mut entry = new_entry(AGENT_ID, T0_US);
        entry.session_key.clear();
        entries.insert(AGENT_ID, entry);

        let datagram = kcp_datagram(KcpCommand::Push, 0, b"no-key");
        handle_datagram(&mut entries, &keys, &hub, None, &datagram, peer(), T0_US + 1_000).await;

        let entry = entries.get(&AGENT_ID).unwrap();
        assert!(entry.kcp.is_none(), "取不到会话密钥时不得建 KCP 会话");
        assert_eq!(entry.last_seen_us, T0_US, "被丢弃的包不应给通道续命");
    }

    /// 通道建立后 KCP 会话直接复用条目里缓存的密钥，不再回查密钥源。
    #[tokio::test]
    async fn kcp_lane_reuses_cached_entry_session_key() {
        let keys = FixedKeys(HashMap::new());
        let hub = FrameSink::new();
        let mut entries = HashMap::new();
        entries.insert(AGENT_ID, new_entry(AGENT_ID, T0_US));

        let datagram = kcp_datagram(KcpCommand::Push, 0, b"cached-key");
        handle_datagram(&mut entries, &keys, &hub, None, &datagram, peer(), T0_US + 1_000).await;

        let entry = entries.get(&AGENT_ID).unwrap();
        assert!(entry.kcp.is_some(), "应直接复用条目缓存的密钥建立 KCP 会话");
        assert!(!entry.kcp_outbox.is_empty(), "Push 段必须回 ACK");
    }

    /// 首次出现的 agent 不在主循环里同步等密钥：首包暂存，密钥由后台任务查回。
    #[tokio::test]
    async fn unknown_agent_datagram_is_deferred_to_background_key_lookup() {
        let keys = Arc::new(keys_for(AGENT_ID, &TEST_KEY));
        let entries = HashMap::new();
        let mut pending_lookups = HashMap::new();
        let (key_ready_tx, mut key_ready_rx) = mpsc::channel(4);
        let datagrams = p_frame_datagrams(AGENT_ID, &test_payload(64), T0_US);

        assert!(
            defer_unknown_agent_datagram(
                &entries,
                &mut pending_lookups,
                &keys,
                &key_ready_tx,
                &datagrams[0],
                peer(),
                T0_US,
            ),
            "首次出现的 agent 首包应转交后台查密钥"
        );
        assert!(pending_lookups.contains_key(&AGENT_ID), "首包应暂存等待密钥返回");

        // 后台任务查回密钥并经 channel 交回主循环。
        let (agent_id, key) = tokio::time::timeout(Duration::from_secs(1), key_ready_rx.recv())
            .await
            .expect("密钥查询结果不应超时")
            .expect("密钥查询结果 channel 应保持打开");
        assert_eq!(agent_id, AGENT_ID);
        assert_eq!(key, Some(TEST_KEY.to_vec()));

        // 已有通道的 agent 不再进入延迟路径。
        let mut entries = HashMap::new();
        entries.insert(AGENT_ID, new_entry(AGENT_ID, T0_US));
        assert!(
            !defer_unknown_agent_datagram(
                &entries,
                &mut pending_lookups,
                &keys,
                &key_ready_tx,
                &datagrams[0],
                peer(),
                T0_US + 1_000,
            ),
            "已建通道的 agent 必须继续走同步路径"
        );
    }

    /// conv 不匹配的段不会让会话回 ACK。
    #[tokio::test]
    async fn kcp_conv_mismatch_does_not_ack() {
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let hub = FrameSink::new();
        let mut entries = HashMap::new();
        entries.insert(AGENT_ID, new_entry(AGENT_ID, T0_US));

        let conv = derive_conv(&TEST_KEY).wrapping_add(1);
        assert_ne!(conv, derive_conv(&TEST_KEY));
        let mut datagram = vec![TRANSPORT_LANE_KCP];
        let segment = KcpSegment {
            conv,
            cmd: KcpCommand::Push,
            frg: 0,
            wnd: KCP_RCV_WND,
            ts: 0,
            sn: 0,
            una: 0,
        };
        segment.encode(b"wrong-conv", &mut datagram).unwrap();

        handle_datagram(&mut entries, &keys, &hub, None, &datagram, peer(), T0_US).await;

        let entry = entries.get(&AGENT_ID).unwrap();
        assert!(entry.kcp.is_some(), "段头合法时会先建会话，conv 由会话自己比对");
        assert!(entry.kcp_outbox.is_empty(), "conv 不匹配的段不得回 ACK");
    }

    /// 空闲回收时 KCP 会话跟着条目一起释放。
    #[test]
    fn kcp_session_is_released_with_idle_entry() {
        let hub = FrameSink::new();
        let mut entries = HashMap::new();
        let mut entry = new_entry(AGENT_ID, T0_US);
        entry.kcp = Some(KcpSession::from_session_id(&TEST_KEY));
        entries.insert(AGENT_ID, entry);

        prune_idle_entries(&mut entries, &hub, T0_US + SCREEN_UDP_ENTRY_IDLE_TIMEOUT_US);

        assert!(entries.is_empty(), "超时条目连同 KCP 会话一起释放");
    }

    /// KCP 完整消息走真实数据报入口：拆头 → 原生 handler → 事件总线，并回 ACK。
    ///
    /// `dispatch_kcp_message` 的用例直接调派发函数，绕过了会话与 mux；这条
    /// 用例从客户端 `KcpSession` 发一条 2560 消息，经 `handle_datagram` 收包、
    /// 重组、派发，覆盖「线缆到业务」的整条链路。
    #[tokio::test]
    async fn kcp_full_message_reaches_data_plane_handler() {
        use red_cell_common::operator::OperatorMessage;

        let hub = FrameSink::new();
        let keys = keys_for(AGENT_ID, &TEST_KEY);
        let mut entries = HashMap::new();

        // KCP 段头没有 agent_id，先由屏幕 lane 把 peer 注册进表。
        let screen = p_frame_datagrams(AGENT_ID, &test_payload(256), T0_US);
        handle_datagram(&mut entries, &keys, &hub, None, &screen[0], peer(), T0_US).await;

        let events = EventBus::new(8);
        let mut receiver = events.subscribe();
        // 2530 下载回调要落库，这里用内存库把下载表与 agent 注册表一起装好；
        // 本用例只走 2560，注册表保持空即可。
        let database = Database::connect_in_memory().await.expect("内存库应可连接");
        let registry = AgentRegistry::new(database.clone());
        let plane = KcpDataPlane {
            events: events.clone(),
            downloads: DownloadTracker::new(1024 * 1024),
            registry,
            database,
        };

        // 2560 通道 + 原生 memfile 回执体（mem_file_id / success），全部小端。
        let mut message = Vec::new();
        message.extend_from_slice(&crate::screen_udp_kcp_dispatch::KCP_CHAN_MEMFILE.to_le_bytes());
        message.extend_from_slice(&0x1234_u32.to_le_bytes());
        message.extend_from_slice(&1_u32.to_le_bytes());

        let mut client = KcpSession::from_session_id(&TEST_KEY);
        assert_eq!(client.send(&message, 0), message.len(), "单条小消息应整段入队");
        let datagrams = client.tick(0);
        assert!(!datagrams.is_empty(), "首次 tick 必须把入队消息发出去");

        // 派发已从收包路径外移到单写者队列：这里按生产路径建队列 + worker，
        // 让用例覆盖「收包 → 入队 → 串行派发 → 事件广播」整条链路。
        let (dispatch_tx, dispatch_rx) = mpsc::channel(8);
        let worker = tokio::spawn(dispatch_kcp_worker(plane.clone(), dispatch_rx));
        for datagram in &datagrams {
            handle_datagram(
                &mut entries,
                &keys,
                &hub,
                Some(&dispatch_tx),
                datagram,
                peer(),
                T0_US + 1_000,
            )
            .await;
        }
        drop(dispatch_tx);
        worker.await.expect("派发 worker 应正常结束");

        let event = receiver.recv().await.expect("2560 消息应经事件总线广播");
        let OperatorMessage::AgentResponse(response) = event else {
            panic!("应为 AgentResponse，实际 {event:?}");
        };
        assert_eq!(
            response.info.extra.get("Type"),
            Some(&serde_json::Value::String("Good".to_owned())),
            "注册成功应为 Good"
        );
        assert!(
            !entries.get(&AGENT_ID).unwrap().kcp_outbox.is_empty(),
            "收到 Push 段后必须排队 ACK"
        );
    }

    /// 同 agent 的多条 KCP 消息经单写者队列后必须保持入队顺序。
    ///
    /// 下载 chunk 与 close 回调按到达次序落盘，若派发改成并发 `spawn`，
    /// 落库顺序会被打乱。这条用例直接向队列压三条 2560 消息，断言事件
    /// 广播的次序与入队一致。
    #[tokio::test]
    async fn kcp_dispatch_queue_preserves_order() {
        use red_cell_common::operator::OperatorMessage;

        let events = EventBus::new(8);
        let mut receiver = events.subscribe();
        let database = Database::connect_in_memory().await.expect("内存库应可连接");
        let registry = AgentRegistry::new(database.clone());
        let plane = KcpDataPlane {
            events: events.clone(),
            downloads: DownloadTracker::new(1024 * 1024),
            registry,
            database,
        };

        let (sender, receiver_queue) = mpsc::channel(8);
        let worker = tokio::spawn(dispatch_kcp_worker(plane, receiver_queue));
        for mem_file_id in 1u32..=3 {
            let mut message = Vec::new();
            message
                .extend_from_slice(&crate::screen_udp_kcp_dispatch::KCP_CHAN_MEMFILE.to_le_bytes());
            message.extend_from_slice(&mem_file_id.to_le_bytes());
            message.extend_from_slice(&1_u32.to_le_bytes());
            sender.send((AGENT_ID, message)).await.expect("派发队列应可用");
        }
        drop(sender);
        worker.await.expect("派发 worker 应正常结束");

        for expected in 1u32..=3 {
            let event = receiver.recv().await.expect("每条消息都应广播事件");
            let OperatorMessage::AgentResponse(response) = event else {
                panic!("应为 AgentResponse，实际 {event:?}");
            };
            let message = response.info.extra.get("Message").and_then(|value| value.as_str());
            assert!(
                message.is_some_and(|text| text.contains(&format!("Memory file {expected:x} "))),
                "派发应保持入队顺序，第 {expected} 条实际: {message:?}"
            );
        }
    }

    /// C3 回归：派发队列满（capacity == 0）时 `drain_kcp_to_queue` 必须停手，
    /// 把完整消息留在 KCP 接收缓冲里而不是抽干丢弃；等队列腾出空位后再抽出零丢失。
    #[tokio::test]
    async fn kcp_backpressure_keeps_messages_until_queue_has_capacity() {
        let key = [0x42u8; SCREEN_KEY_LEN];
        let mut client = KcpSession::from_session_id(&key);
        let mut server = KcpSession::from_session_id(&key);

        assert_eq!(client.send(b"chunk-one", 0), 9);
        assert_eq!(client.send(b"chunk-two", 0), 9);
        let datagrams = client.tick(10);
        assert!(!datagrams.is_empty(), "tick 必须产出 KCP 数据报");
        for packet in &datagrams {
            let _ = server.on_datagram(packet, 30);
        }

        // 容量为 1 的队列：第一拍只取走第一条，第二条留在 KCP 内不丢失。
        let (tx, mut rx) = mpsc::channel(1);
        drain_kcp_to_queue(AGENT_ID, &mut server, Some(&tx));
        assert_eq!(tx.capacity(), 0, "队列应恰好填满 1 槽");

        let (id1, msg1) = rx.recv().await.expect("第一条应入队");
        assert_eq!(id1, AGENT_ID);
        assert_eq!(msg1, b"chunk-one");

        // 释放空位后再抽一次：第二条完整吐出，零静默丢包。
        drain_kcp_to_queue(AGENT_ID, &mut server, Some(&tx));
        let (id2, msg2) = rx.recv().await.expect("第二条应在空位恢复后送出");
        assert_eq!(id2, AGENT_ID);
        assert_eq!(msg2, b"chunk-two");
    }
}
