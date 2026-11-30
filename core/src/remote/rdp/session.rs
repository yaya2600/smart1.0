//! RDP 会话任务：建连握手 + `ActiveStage` 驱动。
//!
//! 为什么把会话循环拆出来：ironrdp 的 `FramedWrite::write_all` 明确不可取消，
//! 不能和 `read_pdu` 一起丢进 `select!`；所以写半部独占一个任务，所有要发的
//! 帧先排进 `outbox`，由写任务按 FIFO 写出，主循环只做非阻塞投递。
//! 这样即使对端停止读取导致发送缓冲满，读事件和命令通道也不会被拖住。
//! `read_pdu` 本身可取消，允许和命令通道一起等。
//!
//! 握手阶段（TCP → X.224 → TLS → CredSSP → 能力交换）必须由同一条 future
//! 跑完，`ConnectionResult` 里带着 `ActiveStage` 需要的全部协商结果；
//! 拆成两段会让 `ActiveStage` 重新协商，等于多开一条连接。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tracing::{debug, info, trace, warn};

use ironrdp_cliprdr::CliprdrClient;
use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::ClipboardFormatId;
use ironrdp_connector::ServerName;
use ironrdp_connector::connection_activation::{
    ConnectionActivationFactory, ConnectionActivationState,
};
use ironrdp_core::WriteBuf;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::geometry::InclusiveRectangle;
use ironrdp_pdu::input::fast_path::FastPathInputEvent;
use ironrdp_pdu::input::mouse::PointerFlags;
use ironrdp_rdpsnd::client::{Rdpsnd, RdpsndDvcState};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite, single_sequence_step_read, split_tokio_framed};

use super::RdpConnectOptions;
use super::clipboard::{ClipboardBackend, TEXT_FORMATS};
use super::config::build_config;
use super::dvc::build_drdynvc;
use super::error::{
    RDP_CONNECT_FAILED, RDP_NEGOTIATION_FAILED, RDP_PROTOCOL_ERROR, RDP_TLS_FAILED, RdpError,
};
use super::frame::{
    BYTES_PER_PIXEL, DirtyArea, FrameUpdate, MAX_DESKTOP_EDGE, MIN_DESKTOP_EDGE, RectFormat,
    RectPayload, next_sequence,
};
use super::pointer::{RdpCursorBitmap, RdpPointer};
use crate::remote::REMOTE_LOG_TARGET;

/// 本地 socket 是否启用 Nagle 关闭：RDP 是交互流量，小包延迟优先。
const TCP_NO_DELAY: bool = true;

/// 帧通道容量：只留最新几帧，满了就丢旧帧。
///
/// 前端是轮询取帧，积压多帧只会拖高延迟；但容量必须大于「前端一次轮询的帧数」，
/// 否则服务端连发两帧、前端晚一拍取帧时就会丢帧，表现为画面卡顿。
/// 4 帧 × 约 1 MB 的压缩帧在内存上可接受，取 4 是延迟与丢帧的折中。
pub(super) const FRAME_CHANNEL_CAPACITY: usize = 4;

/// 缩放请求在服务端能力包到达后允许重发的最短间隔。
///
/// 真机上 DisplayControl 能力包会先到，但桌面还没完全接管；立刻下发 `MonitorLayout`
/// 会被服务端静默丢弃（实测收不到 `Deactivate All`），隔约 2 秒再发即生效。
/// 取 2 秒既越过这个空窗，又不会把重试拖得太久。
const RESIZE_RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// 缩放请求最多下发次数：按 `RESIZE_RETRY_INTERVAL` 约覆盖 10 秒。
/// 超过仍无响应就放弃并记 warn，避免服务端始终不理时请求永久挂着。
const RESIZE_MAX_ATTEMPTS: u32 = 6;

/// 等待重发缩放请求的轮询节拍。
///
/// 读事件不一定连续（静态桌面可能长时间没有帧更新），只靠收包触发重试会让
/// 排队请求卡死；这个节拍保证即使没有协议数据也能按时醒来补发。
const RESIZE_RETRY_TICK: Duration = Duration::from_millis(500);

/// 剪贴板意图的兜底节拍。
///
/// 剪贴板协商、拉取和应答都不产生帧更新，桌面静止时 `select!` 会一直等读包。
/// 没有这个定时分支，用户复制文本后要等下一次输入或画面变化才会真正发包。
/// 1 秒足够让意图落地，又不会让空转唤醒太频繁。
const CLIPRDR_RETRY_TICK: Duration = Duration::from_secs(1);

/// 单次 socket 写入的上限。
///
/// 真机排障结论：对端不读、发送缓冲满时 `write_all` 会永久 await，主循环因此
/// 连 `cmd_rx` 都不再轮询（键鼠提交了但“已应用”不再出现）。写任务里加超时，
/// 超时就判会话失效，让前端重连，绝不拖着整个会话假死。
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// 写队列容量：写任务独立后，主循环只投递不等待。
/// 64 个待发 PDU 足够覆盖输入突发；真排满说明对端长期不读，直接判会话失效。
const WRITE_QUEUE_CAPACITY: usize = 64;

/// 重建激活时单步读的上限：服务端不回 PDU 时不能无限等。
const REACTIVATE_STEP_TIMEOUT: Duration = Duration::from_secs(15);

/// 会话退出前等待写队列排空的时间：保证关闭 PDU 有机会写出去。
const WRITER_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// 排队等待重发的缩放请求。
///
/// 用户（或 AI）常在建连后立刻要求缩放，此时 DisplayControl 能力包可能还没到；
/// 请求不能丢，也不能无限重发，所以带上「下次可发时间」和「已发次数」两个状态。
struct PendingResize {
    /// 目标桌面宽度（像素）。
    width: u16,
    /// 目标桌面高度（像素）。
    height: u16,
    /// 下一次允许重发的时间点；早于它只等待，不发包。
    next_attempt: Instant,
    /// 已下发次数，用于上限判定与日志。
    attempts: u32,
}

impl PendingResize {
    /// 新建一个立即允许首次下发的请求。
    fn new(width: u16, height: u16) -> Self {
        Self { width, height, next_attempt: Instant::now(), attempts: 0 }
    }
}

/// TLS 升级后的流类型要跨 `TcpStream` 与 `TlsStream<TcpStream>` 两种具体类型，用 trait object 擦除。
pub(crate) trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> AsyncReadWrite for T {}

/// 协商完成后留在手上的帧流。
pub(crate) type SessionFramed = ironrdp_tokio::TokioFramed<Box<dyn AsyncReadWrite>>;

/// 拆帧后的读半部：保留 `read_pdu` 与 `last_read_at`。
type SessionReader = ironrdp_tokio::TokioFramed<ReadHalf<Box<dyn AsyncReadWrite>>>;

/// 拆帧后的写半部：只剩 `write_all`，且明确不可取消。
type SessionWriter = ironrdp_tokio::TokioFramed<WriteHalf<Box<dyn AsyncReadWrite>>>;

/// CredSSP 的 KDC 代理回调。
///
/// 这个回调只在服务端要求 Kerberos 代理取票时触发；本机只做账号密码 NLA，
/// 走到这里说明该服务器不接受密码认证，直接报错比静默卡住更容易定位。
struct RdpNetworkClient;

impl ironrdp_tokio::NetworkClient for RdpNetworkClient {
    async fn send(
        &mut self,
        _request: &ironrdp_connector::sspi::generator::NetworkRequest,
    ) -> ironrdp_connector::ConnectorResult<Vec<u8>> {
        Err(ironrdp_connector::general_err!("网络回调仅 Kerberos KDC 代理使用，本机不支持"))
    }
}

/// 从命令层发给会话任务的指令。
///
/// 用通道而不是共享锁：会话循环是唯一能碰 socket 的一方，命令层只投递意图，
/// 避免「读帧」和「写输入」抢同一把锁把帧序拖住。
pub(crate) enum SessionCommand {
    /// 一批已编码的 FastPath 键鼠事件。
    Input(Vec<FastPathInputEvent>),
    /// 请求远端桌面改成指定尺寸（像素，已夹取）。
    Resize { width: u16, height: u16 },
    /// 本地剪贴板文本，交给 CLIPRDR 通告给远端。
    ClipboardText(String),
    /// 发关闭 PDU 后退出会话循环。
    Close,
}

/// 会话循环持有的全部状态。
///
/// 用结构体而不是一长串参数：`run` 内部再拆不会让调用点变清楚，
/// 反而会触发 `too_many_arguments`。
pub(crate) struct SessionRuntime {
    /// 协商结果：`ActiveStage` 的 8 个构造字段都从这里取。
    pub(crate) connection: ironrdp_connector::ConnectionResult,
    /// 已完成 TLS/CredSSP 的帧流。
    pub(crate) framed: SessionFramed,
    /// 服务端是否允许 FastPath 输入；不允许时输入只能丢弃（慢速通道留 D-9）。
    pub(crate) input_fastpath: bool,
    /// 与 `RdpConnection` 共享的帧序号，供 `last_sequence` 直读。
    pub(crate) sequence: Arc<AtomicU64>,
    /// 与 `RdpConnection` 共享的存活标记。
    pub(crate) alive: Arc<AtomicBool>,
    /// 命令接收端。
    pub(crate) cmd_rx: tokio::sync::mpsc::Receiver<SessionCommand>,
    /// 帧发送端；满了就丢帧，不阻塞协议处理。
    pub(crate) frame_tx: tokio::sync::mpsc::Sender<FrameUpdate>,
    /// 与 `RdpConnection` 共享的远端桌面宽度：重建激活后尺寸可能变化，输入坐标换算要跟上。
    pub(crate) width: Arc<AtomicU16>,
    /// 与 `RdpConnection` 共享的远端桌面高度，理由同 `width`。
    pub(crate) height: Arc<AtomicU16>,
    /// 指针状态发送端；只保留最新态，满了就丢。
    pub(crate) pointer_tx: tokio::sync::mpsc::Sender<RdpPointer>,
    /// 目标主机名，只用于日志。
    pub(crate) host: String,
}

/// RDP 整段握手（TCP → X.224 → TLS → CredSSP → 能力交换）的总超时上限。
///
/// 不加超时时，丢包黑洞或假死端口会永久挂住 `spawn_blocking` 线程，
/// 并把 `rdp_open_guard` 同主机互斥锁永久锁死直到进程重启。
const RDP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// 校验远端服务端通告的桌面尺寸是否落在安全范围（`200..=8192`）。
///
/// 异常或恶意服务端可通告 `65535×65535`，若直接传给 `DecodedImage::new` 与
/// `composite` 缓冲会立即触发约 16 GiB 分配导致整进程 OOM 崩溃。
fn validate_server_desktop_size(width: u16, height: u16) -> Result<(), RdpError> {
    if !(MIN_DESKTOP_EDGE..=MAX_DESKTOP_EDGE).contains(&width)
        || !(MIN_DESKTOP_EDGE..=MAX_DESKTOP_EDGE).contains(&height)
    {
        return Err(RdpError::new(
            RDP_PROTOCOL_ERROR,
            format!(
                "服务端返回的桌面尺寸 {width}x{height} 超出安全范围（{MIN_DESKTOP_EDGE}..={MAX_DESKTOP_EDGE}）"
            ),
        ));
    }
    Ok(())
}

/// 为握手 future 施加总超时；单独抽出以便单测用毫秒级超时验证。
async fn run_with_handshake_timeout<F, T>(
    timeout: Duration,
    host: &str,
    port: u16,
    fut: F,
) -> Result<T, RdpError>
where
    F: std::future::Future<Output = Result<T, RdpError>>,
{
    match tokio::time::timeout(timeout, fut).await {
        Ok(result) => result,
        Err(_) => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                port,
                timeout_secs = timeout.as_secs(),
                "RDP 建连握手超时"
            );
            Err(RdpError::new(
                RDP_CONNECT_FAILED,
                format!("RDP 建连或握手超过 {} 秒超时", timeout.as_secs()),
            ))
        }
    }
}

/// 握手：TCP → X.224 → TLS → CredSSP → 能力交换，返回协商结果与可用帧流。
///
/// 不在这里建 `RdpInputEncoder`：编码器属于命令层状态（键位、鼠标位置），
/// 会话任务只接收已编码事件，避免两边各存一份造成坐标漂移。
pub(crate) async fn handshake(
    options: &RdpConnectOptions,
    host: &str,
    width: u16,
    height: u16,
    clipboard: Box<dyn CliprdrBackend>,
    static_audio: Rdpsnd,
    dvc_audio: RdpsndDvcState,
) -> Result<(ironrdp_connector::ConnectionResult, SessionFramed), RdpError> {
    run_with_handshake_timeout(
        RDP_HANDSHAKE_TIMEOUT,
        host,
        options.port,
        handshake_inner(options, host, width, height, clipboard, static_audio, dvc_audio),
    )
    .await
}

/// 实际执行握手的内部函数，由 [`handshake`] 统一施加总超时。
async fn handshake_inner(
    options: &RdpConnectOptions,
    host: &str,
    width: u16,
    height: u16,
    clipboard: Box<dyn CliprdrBackend>,
    static_audio: Rdpsnd,
    dvc_audio: RdpsndDvcState,
) -> Result<(ironrdp_connector::ConnectionResult, SessionFramed), RdpError> {
    let stream = TcpStream::connect((host, options.port))
        .await
        .map_err(|error| RdpError::new(RDP_CONNECT_FAILED, format!("TCP 连接失败: {error}")))?;
    stream.set_nodelay(TCP_NO_DELAY).map_err(|error| {
        RdpError::new(RDP_CONNECT_FAILED, format!("设置 TCP_NODELAY 失败: {error}"))
    })?;
    let client_addr = stream
        .local_addr()
        .map_err(|error| RdpError::new(RDP_CONNECT_FAILED, format!("读取本端地址失败: {error}")))?;

    // ① X.224 / 安全协议协商：`connect_begin` 跑到需要 TLS 升级的那一步为止。
    let mut framed = ironrdp_tokio::TokioFramed::new(stream);
    // DRDYNVC 必须在握手前挂成静态通道；DisplayControl 与声音 DVC 作为它的动态
    // 通道注册，否则 `ActiveStage::encode_resize` 拿不到客户端、远端也不会开
    // `AUDIO_PLAYBACK_DVC`。
    // 静态 RDPSND 另外单挂一条：没有多传输 UDP 隧道时，服务端只会往静态通道下发 wave。
    let mut connector =
        ironrdp_connector::ClientConnector::new(build_config(options, width, height), client_addr)
            .with_static_channel(build_drdynvc(dvc_audio))
            .with_static_channel(static_audio)
            // CLIPRDR 也是静态通道：不挂上，服务端不会协商剪贴板能力。
            .with_static_channel(CliprdrClient::new(clipboard));
    let should_upgrade =
        ironrdp_tokio::connect_begin(&mut framed, &mut connector).await.map_err(|error| {
            RdpError::new(RDP_NEGOTIATION_FAILED, format!("RDP 协商起步失败: {error}"))
        })?;

    // ② TLS 升级。协商阶段多读的字节要原样带回去，不能丢，所以用 `into_inner()`。
    let (initial_stream, leftover) = framed.into_inner();
    let (tls_stream, tls_cert) = ironrdp_tls::upgrade(initial_stream, host)
        .await
        .map_err(|error| RdpError::new(RDP_TLS_FAILED, format!("TLS 升级失败: {error}")))?;
    let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);

    // ③ CredSSP 用服务端 TLS 证书里的公钥做通道绑定；给错公钥 NLA 会直接失败。
    let server_public_key = ironrdp_tls::extract_tls_server_public_key(&tls_cert)
        .ok_or_else(|| RdpError::new(RDP_TLS_FAILED, "TLS 证书缺少服务端公钥"))?
        .to_vec();
    let erased: Box<dyn AsyncReadWrite> = Box::new(tls_stream);
    let mut upgraded_framed = ironrdp_tokio::TokioFramed::new_with_leftover(erased, leftover);
    let outcome = ironrdp_tokio::connect_finalize(
        upgraded,
        connector,
        &mut upgraded_framed,
        &mut RdpNetworkClient,
        ServerName::new(host.to_owned()),
        server_public_key,
        None,
    )
    .await
    .map_err(|error| RdpError::new(RDP_NEGOTIATION_FAILED, format!("RDP 协商定稿失败: {error}")))?;

    let connection = outcome.into_connected().map_err(|error| {
        RdpError::new(
            RDP_NEGOTIATION_FAILED,
            format!("连接定稿失败（服务端要求重定向，本机不跟随）: {error}"),
        )
    })?;
    validate_server_desktop_size(connection.desktop_size.width, connection.desktop_size.height)?;

    // 取证：把真正 join 成功的静态通道逐条打出来。服务端「协商成功但零包」时，
    // 第一件事必须分清是通道没进协商，还是进来了但服务端不发；否则只能靠猜。
    // 通道名没有 `Display` 实现，只能用 `?`（Debug）打印。
    for (key, svc) in connection.static_channels.iter_by_key() {
        let name = svc.channel_name();
        let channel_id = connection.static_channels.get_channel_id_by_channel_name(&name);
        info!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            key = ?key,
            channel_name = ?name,
            channel_id = ?channel_id,
            "RDP 静态通道已加入协商"
        );
    }

    Ok((connection, upgraded_framed))
}

/// 会话循环的下一步意图：继续等、停下，或先重建激活再继续。
enum LoopControl {
    /// 继续等命令/协议数据。
    Continue,
    /// 会话已终止（对端关闭、协议要求断开、帧通道消失）。
    Stop,
    /// 服务端要求 Deactivation-Reactivation：回到循环顶部重跑激活序列。
    Reactivate,
}

/// 会话主循环：单写者 + 单读者，命令与协议数据在 `select!` 里二选一。
pub(crate) async fn run(runtime: SessionRuntime) {
    let SessionRuntime {
        connection,
        framed,
        input_fastpath,
        sequence,
        alive,
        width,
        height,
        mut cmd_rx,
        frame_tx,
        pointer_tx,
        host,
    } = runtime;

    // 重建激活需要重新跑一遍能力交换；工厂在握手阶段已捕获通道 id 与连接配置，克隆一份留在循环里。
    let activation_factory = connection.activation_factory.clone();

    let (mut reader, writer) = split_tokio_framed(framed);

    // 写半部交给独立任务：主循环只投递字节，绝不在 `write_all` 上 await。
    // 这样即使对端长时间不读，读事件与 `cmd_rx` 仍能继续被轮询，键鼠不会假死。
    let (writer_tx, writer_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
    let mut writer_task = tokio::spawn(write_task(writer, writer_rx, host.clone()));

    // 图像缓冲以握手协商尺寸开局。缩放请求经 DisplayControl 下发后，服务端会走
    // Deactivation-Reactivation；`reactivate_stage` 用新的 desktop_size 重建缓冲并回写
    // 共享的宽高原子量，因此这里不需要（也无法）在会话中途原地改尺寸。
    let desktop = connection.desktop_size;
    let mut image = DecodedImage::new(PixelFormat::RgbA32, desktop.width, desktop.height);

    let mut stage = ActiveStageBuilder {
        static_channels: connection.static_channels,
        user_channel_id: connection.user_channel_id,
        io_channel_id: connection.io_channel_id,
        message_channel_id: connection.message_channel_id,
        share_id: connection.share_id,
        compression_type: connection.compression_type,
        enable_server_pointer: connection.enable_server_pointer,
        pointer_software_rendering: connection.pointer_software_rendering,
    }
    .build();

    let mut outbox: VecDeque<Vec<u8>> = VecDeque::new();
    let mut closing = false;
    // 延迟到循环顶部再重建：select! 分支里不能直接 await 整段激活序列，否则会拖住关闭判定。
    let mut pending_reactivate = false;
    // 上一张光标位图的指纹：服务端会重复下发同一张位图，前端只需要收到变化。
    let mut last_pointer_fingerprint: Option<u64> = None;
    // 最近一次用户请求的远端尺寸。DisplayControl 能力包要等登录桌面后才到（真机实测约 2 秒），
    // 早到的缩放请求先记在这里，能力就绪后的下一次收包补发，不能直接丢掉。
    let mut pending_resize: Option<PendingResize> = None;

    loop {
        // 线程不能被 abort：外部 `request_close` / `Drop` 只置死标记，
        // 这里必须自己看到它并主动收尾，否则对端不理我们时会永久占着 socket。
        // 用 `Relaxed` 足够：只关心最终可见，先后顺序由 socket 读写本身保证。
        if !closing && !alive.load(Ordering::Relaxed) {
            match stage.graceful_shutdown() {
                Ok(outputs) => {
                    // 关闭 PDU 先排进 outbox，由下面的刷写统一下发；
                    // 这里即使返回 Stop 也不提前 break，保证 close PDU 写得出去。
                    let damage = stage.take_damage_regions();
                    if let LoopControl::Reactivate = dispatch_outputs(
                        outputs,
                        &image,
                        &sequence,
                        &frame_tx,
                        &mut outbox,
                        &host,
                        &pointer_tx,
                        &mut last_pointer_fingerprint,
                        &damage,
                    ) {
                        pending_reactivate = true;
                    }
                }
                Err(error) => debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    %error,
                    "RDP 关闭 PDU 生成失败"
                ),
            }
            closing = true;
        }

        // 剪贴板意图统一在这里落地：上一轮读包/输入/命令产生的标志，本轮开头转成 SVC 消息。
        flush_cliprdr_actions(&mut stage, &mut outbox, &host);

        // 把待发队列投递给写任务：`try_send` 不等待。队列满说明对端长期不读，
        // 继续堆积只会让内存和延迟一起失控，直接判会话失效交给前端重连。
        let mut write_failed = false;
        while let Some(bytes) = outbox.pop_front() {
            match writer_tx.try_send(bytes) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        capacity = WRITE_QUEUE_CAPACITY,
                        "RDP 写队列已满，对端疑似停止读取，会话终止"
                    );
                    write_failed = true;
                    break;
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        "RDP 写任务已退出，会话终止"
                    );
                    write_failed = true;
                    break;
                }
            }
        }
        if write_failed {
            break;
        }
        if closing {
            break;
        }

        // 服务端要求重建激活时先把整个序列跑完，再继续读数据；
        // 序列会更换 share_id 与桌面尺寸，图像缓冲必须一起换掉。
        if pending_reactivate {
            pending_reactivate = false;
            match reactivate_stage(
                &mut reader,
                &writer_tx,
                &activation_factory,
                &mut stage,
                &width,
                &height,
                &host,
            )
            .await
            {
                Ok(new_image) => {
                    image = new_image;
                    // 服务端已按请求的尺寸重建激活：排队请求使命完成，
                    // 留着只会继续重发，必须在这里清掉。
                    if let Some(request) = pending_resize.as_ref()
                        && request.width == width.load(Ordering::SeqCst)
                        && request.height == height.load(Ordering::SeqCst)
                    {
                        info!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            width = request.width,
                            height = request.height,
                            "RDP 缩放已生效，清空排队请求"
                        );
                        pending_resize = None;
                    }
                }
                Err(()) => break,
            }
        }

        tokio::select! {
            // 写任务挂了（超时/断连）也必须立刻退出：只靠读事件可能永远等不到。
            _ = writer_tx.closed() => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "RDP 写任务已退出，会话终止"
                );
                break;
            }
            command = cmd_rx.recv() => {
                // 输入批次（尤其鼠标移动）频率高，降到 debug；生命周期类命令保留 INFO 留痕。
                match &command {
                    Some(SessionCommand::Input(events)) => {
                        debug!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            events = events.len(),
                            "RDP 会话收到输入命令"
                        );
                    }
                    Some(SessionCommand::Resize { width, height }) => {
                        info!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            width,
                            height,
                            "RDP 会话收到缩放命令"
                        );
                    }
                    Some(SessionCommand::ClipboardText(text)) => {
                        info!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            bytes = text.len(),
                            "RDP 会话收到剪贴板推送命令"
                        );
                    }
                    Some(SessionCommand::Close) => {
                        info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话收到关闭命令");
                    }
                    None => {
                        info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话命令通道已关闭");
                    }
                }
                match command {
                    Some(SessionCommand::Input(events)) => {
                        if !input_fastpath {
                            // 服务端没给 FASTPATH_INPUT 能力位时强行发会被直接断连，
                            // 这里只记录一次性的调试信息，慢速输入通道留 D-9。
                            debug!(
                                target: REMOTE_LOG_TARGET,
                                host = %host,
                                count = events.len(),
                                "服务端未通告 FastPath 输入能力，输入已丢弃"
                            );
                            continue;
                        }
                        match stage.process_fastpath_input(&mut image, &events) {
                            Ok(outputs) => {
                                // 先把这批编码事件里的鼠标键位找出来：日志要能回答
                                // 「到底有没有按键、按的是哪个键、落在哪」。
                                let mut press = false;
                                let mut release = false;
                                let mut pointer_x = None;
                                let mut pointer_y = None;
                                let mut pointer_flags: Option<u16> = None;
                                for event in &events {
                                    let FastPathInputEvent::MouseEvent(pdu) = event else {
                                        continue;
                                    };
                                    if !pdu.flags.intersects(
                                        PointerFlags::LEFT_BUTTON
                                            | PointerFlags::RIGHT_BUTTON
                                            | PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
                                    ) {
                                        continue;
                                    }
                                    if pdu.flags.contains(PointerFlags::DOWN) {
                                        press = true;
                                    } else {
                                        release = true;
                                    }
                                    if pointer_flags.is_none() {
                                        pointer_x = Some(pdu.x_position);
                                        pointer_y = Some(pdu.y_position);
                                        pointer_flags = Some(pdu.flags.bits());
                                    }
                                }
                                // 仅点击/松键或异常零输出打 INFO，纯鼠标移动留在 debug，避免每秒刷出上百行。
                                if press || release || outputs.is_empty() {
                                    info!(
                                        target: REMOTE_LOG_TARGET,
                                        host = %host,
                                        events = events.len(),
                                        outputs = outputs.len(),
                                        press,
                                        release,
                                        x = pointer_x,
                                        y = pointer_y,
                                        flags = pointer_flags,
                                        "RDP FastPath 输入已应用"
                                    );
                                } else {
                                    debug!(
                                        target: REMOTE_LOG_TARGET,
                                        host = %host,
                                        events = events.len(),
                                        outputs = outputs.len(),
                                        "RDP FastPath 输入已应用"
                                    );
                                }
                                let damage = stage.take_damage_regions();
                                match dispatch_outputs(
                                    outputs,
                                    &image,
                                    &sequence,
                                    &frame_tx,
                                    &mut outbox,
                                    &host,
                                    &pointer_tx,
                                    &mut last_pointer_fingerprint,
                                    &damage,
                                ) {
                                    LoopControl::Stop => break,
                                    LoopControl::Reactivate => pending_reactivate = true,
                                    LoopControl::Continue => {}
                                }
                            }
                            Err(error) => {
                                warn!(
                                    target: REMOTE_LOG_TARGET,
                                    host = %host,
                                    %error,
                                    "RDP 处理输入失败"
                                );
                            }
                        }
                    }
                    Some(SessionCommand::Resize { width, height }) => {
                        // 尺寸已由 `frame::clamp_desktop_size` 夹到 200..=8192 且偶数，
                        // 满足 MS-RDPEDISP 2.2.2.2.1 对单显示器布局的边界要求。
                        pending_resize = Some(PendingResize::new(width, height));
                        if flush_pending_resize(&mut stage, &mut pending_resize, &mut outbox, &host) {
                            pending_resize = None;
                        }
                    }
                    Some(SessionCommand::Close) => {
                        match stage.graceful_shutdown() {
                            Ok(outputs) => {
                                let damage = stage.take_damage_regions();
                                match dispatch_outputs(
                                    outputs,
                                    &image,
                                    &sequence,
                                    &frame_tx,
                                    &mut outbox,
                                    &host,
                                    &pointer_tx,
                                    &mut last_pointer_fingerprint,
                                    &damage,
                                ) {
                                    LoopControl::Stop => break,
                                    LoopControl::Reactivate => pending_reactivate = true,
                                    LoopControl::Continue => {}
                                }
                            }
                            Err(error) => warn!(
                                target: REMOTE_LOG_TARGET,
                                host = %host,
                                %error,
                                "RDP 生成关闭 PDU 失败"
                            ),
                        }
                        closing = true;
                    }
                    Some(SessionCommand::ClipboardText(text)) => {
                        // 只落字段，不发包：真正的 FormatList 由循环顶部的 flush 统一发，
                        // 保证写路径只有 outbox 一处。
                        if let Some(client) = stage.get_svc_processor_mut::<CliprdrClient>()
                            && let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>()
                        {
                            backend.set_local_text(text);
                        }
                    }
                    None => {
                        // 命令发送端全部消失（连接句柄被丢弃），没有继续读的必要。
                        closing = true;
                    }
                }
            }
            pdu = reader.read_pdu() => {
                match pdu {
                    Ok((action, payload)) => {
                        // 先取到达时间再处理：`last_read_at` 描述的是这一次 socket 读，
                        // 处理完之后再取会混入后续读取的时间点。
                        let received_at = reader.last_read_at();
                        match stage.process(&mut image, action, &payload, received_at) {
                            Ok(outputs) => {
                                let damage = stage.take_damage_regions();
                                match dispatch_outputs(
                                    outputs,
                                    &image,
                                    &sequence,
                                    &frame_tx,
                                    &mut outbox,
                                    &host,
                                    &pointer_tx,
                                    &mut last_pointer_fingerprint,
                                    &damage,
                                ) {
                                    LoopControl::Stop => break,
                                    LoopControl::Reactivate => pending_reactivate = true,
                                    LoopControl::Continue => {}
                                }
                                // DisplayControl 能力包就是普通 DVC 数据，经 `process` 进来；
                                // 处理完这一包后立刻重试排队中的缩放请求。
                                if pending_resize.is_some()
                                    && flush_pending_resize(
                                        &mut stage,
                                        &mut pending_resize,
                                        &mut outbox,
                                        &host,
                                    )
                                {
                                    pending_resize = None;
                                }
                            }
                            Err(error) => {
                                warn!(
                                    target: REMOTE_LOG_TARGET,
                                    host = %host,
                                    %error,
                                    "RDP 处理协议数据失败，会话终止"
                                );
                                break;
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                        info!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            "RDP 对端关闭连接"
                        );
                        break;
                    }
                    Err(error) => {
                        warn!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            %error,
                            "RDP 读取失败，会话终止"
                        );
                        break;
                    }
                }
            }
            // 有缩放请求在等重发时，即使暂时没有协议数据也要按时醒来补发；
            // 否则静态桌面（没有帧更新）会让排队请求一直卡着。
            // 剪贴板意图没有对应的网络读事件，必须靠定时分支落地；
            // 否则静态桌面下会一直挂着，表现为「复制了但远端粘贴不出来」。
            _ = tokio::time::sleep(CLIPRDR_RETRY_TICK), if !closing => {
                // 上游参考客户端在 1 s 节拍里调 `drive_timeouts`，推进剪贴板内部超时状态机；
                // 本版虽不做文件剪贴板，但缺席会让超时分支永不触发，真机上表现为
                // “文本通道已就绪却始终没有后续动作”。返回的消息可能为空，空批次直接跳过。
                let timed_out = stage
                    .get_svc_processor_mut::<CliprdrClient>()
                    .map(|client| client.drive_timeouts());
                match timed_out {
                    Some(Ok(batch)) => match stage.process_svc_processor_messages(batch) {
                        Ok(bytes) if !bytes.is_empty() => outbox.push_back(bytes),
                        Ok(_) => {}
                        Err(error) => debug!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            %error,
                            "RDP 剪贴板超时消息编码失败"
                        ),
                    },
                    Some(Err(error)) => debug!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        %error,
                        "RDP 剪贴板超时驱动失败（不影响文本收发）"
                    ),
                    None => {}
                }
                flush_cliprdr_actions(&mut stage, &mut outbox, &host);
            }
            _ = tokio::time::sleep(RESIZE_RETRY_TICK), if pending_resize.is_some() => {
                if flush_pending_resize(&mut stage, &mut pending_resize, &mut outbox, &host) {
                    pending_resize = None;
                }
            }
        }
    }

    // 先丢弃发送端，让写任务把最后一批（含关闭 PDU）写完再退出。
    drop(writer_tx);
    match tokio::time::timeout(WRITER_DRAIN_TIMEOUT, &mut writer_task).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => debug!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            %error,
            "RDP 写任务异常结束"
        ),
        Err(_) => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                "RDP 写任务排空超时，强制中止"
            );
            writer_task.abort();
        }
    }

    alive.store(false, Ordering::SeqCst);
    info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话任务退出");
}

/// 独立写任务：独占写半部，按 FIFO 把字节写上线。
///
/// 为什么必须独立：`FramedWrite::write_all` 不可取消。把它留在主循环里，
/// 一旦对端停止读取导致发送缓冲满，主循环就会卡在写调用里，
/// 读事件和命令通道全部停摆（真机表现为键鼠提交了、“已应用”不再出现）。
async fn write_task(
    mut writer: SessionWriter,
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    host: String,
) {
    let mut written_pdus: u64 = 0;
    let mut written_bytes: u64 = 0;
    while let Some(bytes) = rx.recv().await {
        let size = bytes.len();
        match tokio::time::timeout(WRITE_TIMEOUT, FramedWrite::write_all(&mut writer, &bytes)).await
        {
            Ok(Ok(())) => {
                written_pdus += 1;
                written_bytes += size as u64;
                trace!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    size,
                    written_pdus,
                    written_bytes,
                    "RDP 写出 PDU"
                );
            }
            Ok(Err(error)) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    size,
                    %error,
                    "RDP 写入失败，写任务退出"
                );
                return;
            }
            Err(_) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    size,
                    timeout_secs = WRITE_TIMEOUT.as_secs(),
                    "RDP 写入超时（对端停止读取），写任务退出"
                );
                return;
            }
        }
    }
    debug!(
        target: REMOTE_LOG_TARGET,
        host = %host,
        written_pdus,
        written_bytes,
        "RDP 写任务收到关闭信号，正常退出"
    );
}

/// 把剪贴板后端累积的意图转成 SVC 消息塞进 `outbox`。
///
/// 为什么必须在会话循环里做：CLIPRDR 回调只拿得到 `&mut backend`，拿不到
/// `&mut Cliprdr`，发包只能回到持有 `ActiveStage` 的这一侧。每轮循环顶部调用一次，
/// 上一轮读包/输入产生的意图就在这一轮写出，延迟不超过一次循环。
///
/// 借用规则：`get_svc_processor_mut` 借 `&mut stage`，`process_svc_processor_messages`
/// 借 `&self`，两者不能同时存活；所以先把消息全部生成到 `batches`，再统一编码。
fn flush_cliprdr_actions(stage: &mut ActiveStage, outbox: &mut VecDeque<Vec<u8>>, host: &str) {
    let mut batches = Vec::new();

    let Some(client) = stage.get_svc_processor_mut::<CliprdrClient>() else {
        return;
    };

    // ① 读一次状态。`pending_response` 必须取走：同一条应答只发一次。
    let Some((want_format_list, has_pending_text, need_announce, response, want_paste)) =
        client.downcast_backend_mut::<ClipboardBackend>().map(|backend| {
            (
                backend.want_format_list,
                backend.pending_text.is_some(),
                backend.pending_text.is_some() && !backend.announced,
                backend.pending_response.take(),
                backend.want_paste,
            )
        })
    else {
        return;
    };

    let ready = client.is_ready();
    // 进 Ready 是剪贴板能收发的前提；只在第一次打印，避免每次 flush 刷屏。
    if ready
        && let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>()
        && !backend.ready_logged
    {
        backend.ready_logged = true;
        info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 剪贴板通道已就绪（Ready）");
    }

    // ② 通告本地格式表。`initiate_copy` 在 Initialization 态会顺带发
    // Capabilities + TemporaryDirectory，这正是客户端进 Ready 的唯一路径。
    // 尚未由用户显式推送本地文本时只发空格式表（`&[]`），既完成 Ready 握手，
    // 又不向远端虚报 `CF_UNICODETEXT` 引诱远端发无意义的 `FormatDataRequest`。
    if want_format_list || need_announce {
        let formats: &[_] = if has_pending_text { &TEXT_FORMATS } else { &[] };
        match client.initiate_copy(formats) {
            Ok(messages) => {
                let mut announced_chars = 0usize;
                if let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>() {
                    backend.want_format_list = false;
                    if let Some(text) = backend.pending_text.as_ref() {
                        backend.announced = true;
                        announced_chars = text.chars().count();
                    }
                }
                // 本地→远端通告也留一条 INFO：剪贴板两个方向各一条，排障时一眼分得清。
                if need_announce {
                    info!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        chars = announced_chars,
                        "RDP 剪贴板已向远端通告本地文本"
                    );
                }
                batches.push(messages);
            }
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 剪贴板格式表发送失败"
            ),
        }
    }

    // ③ 回应远端取数请求。未 Ready 时协议不允许发应答，只能丢弃并记日志。
    if let Some(response) = response {
        match client.submit_format_data(response) {
            Ok(messages) => batches.push(messages),
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 剪贴板应答发送失败"
            ),
        }
    }

    // ④ 拉取远端文本。没 Ready 就保留 `want_paste`，下一轮再试。
    if want_paste && ready {
        match client.initiate_paste(ClipboardFormatId::CF_UNICODETEXT) {
            Ok(messages) => {
                if let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>() {
                    backend.want_paste = false;
                }
                info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 剪贴板已向远端请求文本");
                batches.push(messages);
            }
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 剪贴板拉取远端文本失败"
            ),
        }
    }

    for batch in batches {
        match stage.process_svc_processor_messages(batch) {
            Ok(bytes) if !bytes.is_empty() => outbox.push_back(bytes),
            Ok(_) => {}
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 剪贴板消息编码失败"
            ),
        }
    }
}

/// 尝试把排队中的缩放请求编码进 `outbox`。
///
/// 返回 `true` 表示这条请求已有结论（重试耗尽，或通道根本不存在 / 参数非法），
/// 调用方可以清空 `pending`；返回 `false` 表示请求还要留在队列里继续等。
///
/// 为什么要排队并重发：真机上 DisplayControl 能力包在登录桌面后才下发（实测约 2 秒），
/// 而且能力包刚到时服务端还会短暂丢弃 `MonitorLayout`。早发一次 `None` 就放弃会让
/// 「缩放」表现得像永久失效；能力包到达后按 `RESIZE_RETRY_INTERVAL` 重发，才能穿过
/// 这个空窗，同时用 `RESIZE_MAX_ATTEMPTS` 兜底避免无限循环。
fn flush_pending_resize(
    stage: &mut ActiveStage,
    pending: &mut Option<PendingResize>,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
) -> bool {
    let Some(request) = pending.as_mut() else {
        return true;
    };
    match stage.display_control_ready() {
        // 通道压根没挂：重试也不会变好，直接放弃并说明原因。
        None => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                "RDP 未注册 DisplayControl 通道，本次缩放只能改本地视口"
            );
            return true;
        }
        // 通道在等能力包：保留请求，下一轮收包或节拍到期后再试。
        Some(false) => {
            debug!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                "RDP DisplayControl 能力包未到，缩放请求已排队"
            );
            return false;
        }
        Some(true) => {}
    }
    // 能力包到了也要给服务端留接管桌面的时间：未到重发点就继续等。
    if Instant::now() < request.next_attempt {
        return false;
    }
    match stage.encode_resize(u32::from(request.width), u32::from(request.height), None, None) {
        Some(Ok(bytes)) if bytes.is_empty() => true,
        Some(Ok(bytes)) => {
            info!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                bytes = bytes.len(),
                attempt = request.attempts + 1,
                "RDP 缩放请求已下发，等待服务端重建激活"
            );
            outbox.push_back(bytes);
            request.attempts += 1;
            request.next_attempt = Instant::now() + RESIZE_RETRY_INTERVAL;
            if request.attempts >= RESIZE_MAX_ATTEMPTS {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    width = request.width,
                    height = request.height,
                    attempts = request.attempts,
                    "RDP 缩放多次下发后仍未收到重建激活，放弃本次请求"
                );
                true
            } else {
                false
            }
        }
        Some(Err(error)) => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 编码缩放请求失败"
            );
            true
        }
        // ready()==true 时 `encode_resize` 理论上是 `Some`；真出现 `None`
        // 说明通道状态自相矛盾，当作一次性失败，避免无限循环。
        None => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                "RDP DisplayControl 已就绪但缩放编码返回空"
            );
            true
        }
    }
}

/// 跑完一次 Deactivation-Reactivation 序列，返回按新桌面尺寸重建的图像缓冲。
///
/// 用 `&mut ()` 风格的错误：调用点只有两种选择——换掉图像继续跑，或者整体结束；
/// 具体原因都在这里打过日志，不需要再往上传错误码。
async fn reactivate_stage(
    reader: &mut SessionReader,
    writes: &tokio::sync::mpsc::Sender<Vec<u8>>,
    factory: &ConnectionActivationFactory,
    stage: &mut ActiveStage,
    width: &AtomicU16,
    height: &AtomicU16,
    host: &str,
) -> Result<DecodedImage, ()> {
    let mut sequence = factory.create();
    let mut buf = WriteBuf::new();

    loop {
        match sequence.connection_activation_state() {
            ConnectionActivationState::Finalized {
                desktop_size,
                share_id,
                enable_server_pointer,
                pointer_software_rendering,
                ..
            } => {
                // 先读分块大小再重建：`reactivate` 要 `&mut stage`，顺序写死避免借用冲突。
                let chunk = stage.static_channel_chunk_size();
                if !stage.reactivate(
                    factory.io_channel_id(),
                    factory.user_channel_id(),
                    share_id,
                    enable_server_pointer,
                    pointer_software_rendering,
                    chunk,
                ) {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        chunk,
                        "RDP 重建激活失败：服务端给出的静态通道分块大小非法"
                    );
                    return Err(());
                }
                if let Err(error) =
                    validate_server_desktop_size(desktop_size.width, desktop_size.height)
                {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        width = desktop_size.width,
                        height = desktop_size.height,
                        %error,
                        "RDP 重建激活失败：服务端返回的桌面尺寸非法，拒绝分配帧缓冲"
                    );
                    return Err(());
                }
                width.store(desktop_size.width, Ordering::SeqCst);
                height.store(desktop_size.height, Ordering::SeqCst);
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    width = desktop_size.width,
                    height = desktop_size.height,
                    share_id,
                    "RDP 激活序列已重建"
                );
                return Ok(DecodedImage::new(
                    PixelFormat::RgbA32,
                    desktop_size.width,
                    desktop_size.height,
                ));
            }
            ConnectionActivationState::Redirected { .. } => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "RDP 重建激活期间收到重定向，本机不跟随，会话终止"
                );
                return Err(());
            }
            ConnectionActivationState::Consumed => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "RDP 重建激活序列提前进入 Consumed，会话终止"
                );
                return Err(());
            }
            _ => {}
        }

        let written = match tokio::time::timeout(
            REACTIVATE_STEP_TIMEOUT,
            single_sequence_step_read(reader, &mut sequence, &mut buf),
        )
        .await
        {
            Ok(Ok(written)) => written,
            Ok(Err(error)) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    %error,
                    "RDP 重建激活读取失败，会话终止"
                );
                return Err(());
            }
            Err(_) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    timeout_secs = REACTIVATE_STEP_TIMEOUT.as_secs(),
                    "RDP 重建激活等待服务端超时，会话终止"
                );
                return Err(());
            }
        };
        // 只有这一拍产出了待发字节才写：连接阶段大部分步骤是纯读，空写会把空包送上线。
        if written.size().is_some() {
            let bytes = buf.filled().to_vec();
            match tokio::time::timeout(WRITE_TIMEOUT, writes.send(bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        "RDP 重建激活写入失败：写任务已退出，会话终止"
                    );
                    return Err(());
                }
                Err(_) => {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        timeout_secs = WRITE_TIMEOUT.as_secs(),
                        "RDP 重建激活写入超时，会话终止"
                    );
                    return Err(());
                }
            }
        }
    }
}

/// 把 `ActiveStage` 产出的输出分派到「回写帧」或「取帧通道」。
///
/// 19 个变体全部显式列出：上游没有 `#[non_exhaustive]`，漏一个编译就会报，
/// 升级 ironrdp 时也能立刻看到新增项。
/// 把本轮脏区裁成矩形负载，并返回这些矩形的并集包围盒。
///
/// `DecodedImage` 的像素逐行紧密排列，`data_for_rect` 跨行不连续，所以只能逐行切片拼接。
/// 脏区为空（或全部落在桌面外）时退化成整屏一条 RGBA：首帧、重连、整屏刷新都靠这条兜底。
fn collect_damage_rects(
    image: &DecodedImage,
    damage: &[InclusiveRectangle],
) -> (DirtyArea, Vec<RectPayload>) {
    let width = image.width();
    let height = image.height();
    let stride = image.stride();
    let data = image.data();

    let mut min_x = u16::MAX;
    let mut min_y = u16::MAX;
    let mut max_x = 0u16;
    let mut max_y = 0u16;
    let mut rects: Vec<RectPayload> = Vec::new();

    for region in damage {
        // Rectangle::empty() 是 {0,0,0,0}，按闭区间会算成 1×1，所以先按边界关系过滤。
        if region.right < region.left || region.bottom < region.top {
            continue;
        }
        if region.left >= width || region.top >= height {
            continue;
        }
        let right = region.right.min(width.saturating_sub(1));
        let bottom = region.bottom.min(height.saturating_sub(1));
        let w = right - region.left + 1;
        let h = bottom - region.top + 1;
        let row_bytes = usize::from(w) * BYTES_PER_PIXEL;
        let mut payload = Vec::with_capacity(row_bytes * usize::from(h));
        for row in 0..usize::from(h) {
            let start = (usize::from(region.top) + row) * stride
                + usize::from(region.left) * BYTES_PER_PIXEL;
            payload.extend_from_slice(&data[start..start + row_bytes]);
        }
        min_x = min_x.min(region.left);
        min_y = min_y.min(region.top);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);
        rects.push(RectPayload {
            x: region.left,
            y: region.top,
            w,
            h,
            format: RectFormat::Rgba,
            payload,
        });
    }

    if rects.is_empty() {
        let mut payload = Vec::with_capacity(stride * usize::from(height));
        payload.extend_from_slice(&data[..stride * usize::from(height)]);
        return (
            DirtyArea::full(width, height),
            vec![RectPayload {
                x: 0,
                y: 0,
                w: width,
                h: height,
                format: RectFormat::Rgba,
                payload,
            }],
        );
    }

    (DirtyArea { x: min_x, y: min_y, w: max_x - min_x + 1, h: max_y - min_y + 1 }, rects)
}

#[allow(clippy::too_many_arguments)] // 帧泵需要就地更新多路状态；打包成结构体会把借用关系藏起来，反而更难读
fn dispatch_outputs(
    outputs: Vec<ActiveStageOutput>,
    image: &DecodedImage,
    sequence: &AtomicU64,
    frame_tx: &tokio::sync::mpsc::Sender<FrameUpdate>,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
    pointer_tx: &tokio::sync::mpsc::Sender<RdpPointer>,
    pointer_fingerprint: &mut Option<u64>,
    damage: &[InclusiveRectangle],
) -> LoopControl {
    use tokio::sync::mpsc::error::TrySendError;

    for output in outputs {
        match output {
            ActiveStageOutput::GraphicsUpdate(_) => {
                // 缓冲长度与尺寸对不上时宁可跳过：逐行拷按下标切片，长度不符会直接 panic。
                let expected = image.stride() * usize::from(image.height());
                if image.data().len() < expected {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        width = image.width(),
                        height = image.height(),
                        bytes = image.data().len(),
                        expected,
                        "RDP 图像缓冲长度与桌面尺寸不符，跳过该帧"
                    );
                    continue;
                }
                let frame_sequence = next_sequence(sequence.fetch_add(1, Ordering::SeqCst));
                let (damage_area, rects) = collect_damage_rects(image, damage);
                let update = FrameUpdate {
                    width: image.width(),
                    height: image.height(),
                    sequence: frame_sequence,
                    damage: damage_area,
                    rects,
                };
                match frame_tx.try_send(update) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => debug!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        "RDP 帧通道已满，丢弃一次更新等待下次刷新"
                    ),
                    Err(TrySendError::Closed(_)) => return LoopControl::Stop,
                }
            }
            ActiveStageOutput::ResponseFrame(bytes) => {
                if !bytes.is_empty() {
                    outbox.push_back(bytes);
                }
            }
            ActiveStageOutput::Terminate(reason) => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    reason = %reason.description(),
                    "RDP 服务端发起正常断开"
                );
                return LoopControl::Stop;
            }
            ActiveStageOutput::ServerRedirection(_) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "服务端要求重定向，本机不跟随，会话终止"
                );
                return LoopControl::Stop;
            }
            ActiveStageOutput::AutoReconnectFailed => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "服务端拒绝自动重连，会话终止"
                );
                return LoopControl::Stop;
            }
            ActiveStageOutput::SaveSessionInfo { logon_complete } => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    logon_complete,
                    "RDP 会话信息更新"
                );
            }
            ActiveStageOutput::SessionId(session_id) => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    session_id,
                    "RDP 远端会话 id"
                );
            }
            ActiveStageOutput::LogonErrors(errors) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    ?errors,
                    "RDP 登录告警"
                );
            }
            ActiveStageOutput::DeactivateAll => {
                // 服务端要求整段重建激活；真正跑序列在循环顶部，避免在分派里 await。
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "RDP 收到 Deactivate All，准备重建激活序列"
                );
                return LoopControl::Reactivate;
            }
            ActiveStageOutput::MultitransportRequest(request) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    ?request,
                    "RDP 服务端请求多传输通道（本机未启用）"
                );
            }
            ActiveStageOutput::AutoDetect(request) => {
                trace!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    ?request,
                    "RDP 网络特征探测"
                );
            }
            ActiveStageOutput::AutoReconnectCookie(cookie) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    ?cookie,
                    "RDP 自动重连 Cookie（本机不持久化）"
                );
            }
            ActiveStageOutput::WindowingOrders(orders) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    count = orders.len(),
                    "RDP 窗口订单（未启用 RAIL，忽略）"
                );
            }
            ActiveStageOutput::WindowSurfaceUpdates(updates) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    count = updates.len(),
                    "RDP 窗口表面更新（未启用 RAIL，忽略）"
                );
            }
            ActiveStageOutput::MonitorLayout(monitors) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    count = monitors.len(),
                    "RDP 服务端显示器布局"
                );
            }
            // 指针只要最新态：拖拽时会连续产生位置包，通道满了丢旧的即可；
            // 接收端消失说明前端已不再轮询，忽略即可，不终止会话。
            ActiveStageOutput::PointerDefault => {
                // 服务端接管绘制后，之前的位图缓存作废；下次再下发同一位图要重新送。
                *pointer_fingerprint = None;
                let _ = pointer_tx.try_send(RdpPointer::default_cursor());
            }
            ActiveStageOutput::PointerHidden => {
                *pointer_fingerprint = None;
                let _ = pointer_tx.try_send(RdpPointer::hidden());
            }
            ActiveStageOutput::PointerPosition { x, y } => {
                let _ = pointer_tx.try_send(RdpPointer::position(x, y));
            }
            ActiveStageOutput::PointerBitmap(bitmap) => {
                // ironrdp 只在形状变化时发这个事件；仍按指纹去重，避免服务端重发同一张。
                let Some(cursor) = RdpCursorBitmap::new(
                    bitmap.width,
                    bitmap.height,
                    bitmap.hotspot_x,
                    bitmap.hotspot_y,
                    bitmap.bitmap_data.clone(),
                ) else {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        width = bitmap.width,
                        height = bitmap.height,
                        len = bitmap.bitmap_data.len(),
                        "远端光标位图长度不符，已丢弃"
                    );
                    continue;
                };
                let fingerprint = cursor.fingerprint();
                if *pointer_fingerprint == Some(fingerprint) {
                    continue;
                }
                *pointer_fingerprint = Some(fingerprint);
                let _ = pointer_tx.try_send(RdpPointer::bitmap(Arc::new(cursor)));
            }
        }
    }

    LoopControl::Continue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_server_desktop_size_accepts_bounds_and_rejects_oom_dimensions() {
        assert!(validate_server_desktop_size(MIN_DESKTOP_EDGE, MIN_DESKTOP_EDGE).is_ok());
        assert!(validate_server_desktop_size(1920, 1080).is_ok());
        assert!(validate_server_desktop_size(MAX_DESKTOP_EDGE, MAX_DESKTOP_EDGE).is_ok());

        for (w, h) in [
            (0, 720),
            (1280, 0),
            (MIN_DESKTOP_EDGE - 1, 720),
            (1280, MIN_DESKTOP_EDGE - 1),
            (MAX_DESKTOP_EDGE + 1, 720),
            (1280, MAX_DESKTOP_EDGE + 1),
            (u16::MAX, u16::MAX),
        ] {
            let err = validate_server_desktop_size(w, h)
                .expect_err("超出安全范围的服务端桌面尺寸必须被拒绝");
            assert_eq!(err.code(), RDP_PROTOCOL_ERROR);
        }
    }

    #[tokio::test]
    async fn handshake_timeout_returns_connect_failed() {
        let pending = std::future::pending::<Result<(), RdpError>>();
        let err = run_with_handshake_timeout(Duration::from_millis(20), "127.0.0.1", 3389, pending)
            .await
            .expect_err("挂起的握手必须在超时后返回错误");
        assert_eq!(err.code(), RDP_CONNECT_FAILED);
    }
}
