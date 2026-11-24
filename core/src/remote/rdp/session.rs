//! RDP 会话任务：建连握手 + `ActiveStage` 驱动。
//!
//! 为什么把会话循环拆出来：ironrdp 的 `FramedWrite::write_all` 明确不可取消，
//! 不能和 `read_pdu` 一起丢进 `select!`；所以这里只保留一个写者，所有要发的
//! 帧先排进 `outbox`，在读事件之外顺序写出。`read_pdu` 本身可取消，允许和
//! 命令通道一起等。
//!
//! 握手阶段（TCP → X.224 → TLS → CredSSP → 能力交换）必须由同一条 future
//! 跑完，`ConnectionResult` 里带着 `ActiveStage` 需要的全部协商结果；
//! 拆成两段会让 `ActiveStage` 重新协商，等于多开一条连接。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tracing::{debug, info, trace, warn};

use ironrdp_connector::ServerName;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::input::fast_path::FastPathInputEvent;
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite, split_tokio_framed};

use super::RdpConnectOptions;
use super::config::build_config;
use super::error::{RDP_CONNECT_FAILED, RDP_NEGOTIATION_FAILED, RDP_TLS_FAILED, RdpError};
use super::frame::{RdpFrame, next_sequence};
use crate::remote::REMOTE_LOG_TARGET;

/// 本地 socket 是否启用 Nagle 关闭：RDP 是交互流量，小包延迟优先。
const TCP_NO_DELAY: bool = true;

/// 帧通道容量：只留最新几帧，满了就丢旧帧。
///
/// 前端是轮询取帧，积压多帧只会拖高延迟；容量 2 足够覆盖「取帧前又来一帧」，
/// 再多就是浪费内存。
pub(super) const FRAME_CHANNEL_CAPACITY: usize = 2;

/// TLS 升级后的流类型要跨 `TcpStream` 与 `TlsStream<TcpStream>` 两种具体类型，用 trait object 擦除。
pub(crate) trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> AsyncReadWrite for T {}

/// 协商完成后留在手上的帧流。
pub(crate) type SessionFramed = ironrdp_tokio::TokioFramed<Box<dyn AsyncReadWrite>>;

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
    pub(crate) frame_tx: tokio::sync::mpsc::Sender<RdpFrame>,
    /// 目标主机名，只用于日志。
    pub(crate) host: String,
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
    let mut connector =
        ironrdp_connector::ClientConnector::new(build_config(options, width, height), client_addr);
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

    Ok((connection, upgraded_framed))
}

/// 会话循环的退出意图：协议分派只关心「继续」还是「停下」。
enum LoopControl {
    /// 继续等命令/协议数据。
    Continue,
    /// 会话已终止（对端关闭、协议要求断开、帧通道消失）。
    Stop,
}

/// 会话主循环：单写者 + 单读者，命令与协议数据在 `select!` 里二选一。
pub(crate) async fn run(runtime: SessionRuntime) {
    let SessionRuntime {
        connection,
        framed,
        input_fastpath,
        sequence,
        alive,
        mut cmd_rx,
        frame_tx,
        host,
    } = runtime;

    let (mut reader, mut writer) = split_tokio_framed(framed);

    // 图像缓冲尺寸固定为握手协商值：ironrdp 的 `reset_preserving_pointer` 不对外，
    // 会话中途改尺寸只能改本地视口，真正缩放要走 DisplayControl（D-9）。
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

    loop {
        // 线程不能被 abort：外部 `request_close` / `Drop` 只置死标记，
        // 这里必须自己看到它并主动收尾，否则对端不理我们时会永久占着 socket。
        // 用 `Relaxed` 足够：只关心最终可见，先后顺序由 socket 读写本身保证。
        if !closing && !alive.load(Ordering::Relaxed) {
            match stage.graceful_shutdown() {
                Ok(outputs) => {
                    // 关闭 PDU 先排进 outbox，由下面的刷写统一下发；
                    // 这里即使返回 Stop 也不提前 break，保证 close PDU 写得出去。
                    dispatch_outputs(outputs, &image, &sequence, &frame_tx, &mut outbox, &host);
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

        // 先清空待发队列：写操作不可取消，只能在这里顺序做完。
        let mut write_failed = false;
        while let Some(bytes) = outbox.pop_front() {
            if let Err(error) = FramedWrite::write_all(&mut writer, &bytes).await {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    %error,
                    "RDP 写入失败，会话终止"
                );
                write_failed = true;
                break;
            }
        }
        if write_failed {
            break;
        }
        if closing {
            break;
        }

        tokio::select! {
            command = cmd_rx.recv() => {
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
                                if matches!(
                                    dispatch_outputs(
                                        outputs,
                                        &image,
                                        &sequence,
                                        &frame_tx,
                                        &mut outbox,
                                        &host,
                                    ),
                                    LoopControl::Stop
                                ) {
                                    break;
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
                        match stage.encode_resize(u32::from(width), u32::from(height), None, None) {
                            None => warn!(
                                target: REMOTE_LOG_TARGET,
                                host = %host,
                                width,
                                height,
                                "服务端未协商 DisplayControl，仅改本地视口（D-9 下发）"
                            ),
                            Some(Ok(bytes)) if bytes.is_empty() => {}
                            Some(Ok(bytes)) => outbox.push_back(bytes),
                            Some(Err(error)) => warn!(
                                target: REMOTE_LOG_TARGET,
                                host = %host,
                                %error,
                                "RDP 编码缩放请求失败"
                            ),
                        }
                    }
                    Some(SessionCommand::Close) => {
                        match stage.graceful_shutdown() {
                            Ok(outputs) => {
                                if matches!(
                                    dispatch_outputs(
                                        outputs,
                                        &image,
                                        &sequence,
                                        &frame_tx,
                                        &mut outbox,
                                        &host,
                                    ),
                                    LoopControl::Stop
                                ) {
                                    break;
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
                                if matches!(
                                    dispatch_outputs(
                                        outputs,
                                        &image,
                                        &sequence,
                                        &frame_tx,
                                        &mut outbox,
                                        &host,
                                    ),
                                    LoopControl::Stop
                                ) {
                                    break;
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
        }
    }

    alive.store(false, Ordering::SeqCst);
    info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话任务退出");
}

/// 把 `ActiveStage` 产出的输出分派到「回写帧」或「取帧通道」。
///
/// 19 个变体全部显式列出：上游没有 `#[non_exhaustive]`，漏一个编译就会报，
/// 升级 ironrdp 时也能立刻看到新增项。
fn dispatch_outputs(
    outputs: Vec<ActiveStageOutput>,
    image: &DecodedImage,
    sequence: &AtomicU64,
    frame_tx: &tokio::sync::mpsc::Sender<RdpFrame>,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
) -> LoopControl {
    use tokio::sync::mpsc::error::TrySendError;

    for output in outputs {
        match output {
            ActiveStageOutput::GraphicsUpdate(_) => {
                let frame_sequence = next_sequence(sequence.fetch_add(1, Ordering::SeqCst));
                match RdpFrame::new(
                    image.width(),
                    image.height(),
                    image.data().to_vec(),
                    frame_sequence,
                ) {
                    Some(frame) => match frame_tx.try_send(frame) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => debug!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            "RDP 帧通道已满，丢弃一帧等待下次更新"
                        ),
                        Err(TrySendError::Closed(_)) => return LoopControl::Stop,
                    },
                    None => warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        width = image.width(),
                        height = image.height(),
                        bytes = image.data().len(),
                        "RDP 图像缓冲长度与桌面尺寸不符，跳过该帧"
                    ),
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
                // 会话被要求重新激活；真正跑 Deactivation-Reactivation 需要重建
                // 激活序列，本机暂不做（D-9），先继续读，画面可能短暂停更。
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "RDP 收到 Deactivate All，暂不重建激活序列（D-9）"
                );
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
            // 指针交给前端本地渲染（D-9），会话层不需要留状态。
            ActiveStageOutput::PointerDefault
            | ActiveStageOutput::PointerHidden
            | ActiveStageOutput::PointerPosition { .. }
            | ActiveStageOutput::PointerBitmap(_) => {}
        }
    }

    LoopControl::Continue
}
