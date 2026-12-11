//! RDP 握手与重建激活（Deactivation-Reactivation）序列。
//!
//! 握手阶段（TCP → X.224 → TLS → CredSSP → 能力交换）由同一条 future 跑完并受
//! [`RDP_HANDSHAKE_TIMEOUT`] 总超时约束；重建激活序列每步同时监听外部关闭取消信号，
//! 保证关闭卡顿会话时立刻中止，不再等待 15 秒。

use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use ironrdp_cliprdr::CliprdrClient;
use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_connector::ServerName;
use ironrdp_connector::connection_activation::{
    ConnectionActivationFactory, ConnectionActivationState,
};
use ironrdp_core::WriteBuf;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_rdpsnd::client::RdpsndDvcState;
use ironrdp_session::ActiveStage;
use ironrdp_session::image::DecodedImage;
use ironrdp_tokio::single_sequence_step_read;

use super::super::RdpConnectOptions;
use super::super::audio::AudioSvcChannel;
use super::super::config::{CLIENT_NAME, build_config};
use super::super::dvc::build_drdynvc;
use super::super::error::{
    RDP_CONNECT_FAILED, RDP_NEGOTIATION_FAILED, RDP_PROTOCOL_ERROR, RDP_TLS_FAILED, RdpError,
};
use super::super::frame::{MAX_DESKTOP_EDGE, MIN_DESKTOP_EDGE};
use super::super::rdpdr::RdpdrCompanionChannel;
use super::{AsyncReadWrite, SessionFramed, SessionReader, WRITE_TIMEOUT, wait_for_close};
use crate::remote::REMOTE_LOG_TARGET;

/// 本地 socket 是否启用 Nagle 关闭：RDP 是交互流量，小包延迟优先。
const TCP_NO_DELAY: bool = true;

/// RDP 整段握手（TCP → X.224 → TLS → CredSSP → 能力交换）的总超时上限。
///
/// 不加超时时，丢包黑洞或假死端口会永久挂住阻塞线程池线程，
/// 并把 `rdp_open_guard` 同主机互斥锁永久锁死直到进程重启。
const RDP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// 重建激活时单步读的上限：服务端不回 PDU 时不能无限等。
const REACTIVATE_STEP_TIMEOUT: Duration = Duration::from_secs(15);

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

/// 校验远端服务端通告的桌面尺寸是否落在安全范围（`200..=8192`）。
///
/// 异常或恶意服务端可通告 `65535×65535`，若直接传给 `DecodedImage::new` 与
/// `composite` 缓冲会立即触发约 16 GiB 分配导致整进程 OOM 崩溃。
pub(super) fn validate_server_desktop_size(width: u16, height: u16) -> Result<(), RdpError> {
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
    static_audio: AudioSvcChannel,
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
    static_audio: AudioSvcChannel,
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
    // 同时必须挂无设备伴生 RDPDR：Windows RDS（UmRdpService）在未协商 rdpdr 时会静默扣住
    // 全部 rdpsnd 音频包（[MS-RDPEA] / [MS-RDPEFS] 约束）。
    let mut connector =
        ironrdp_connector::ClientConnector::new(build_config(options, width, height), client_addr)
            .with_static_channel(build_drdynvc(dvc_audio))
            .with_static_channel(static_audio)
            .with_static_channel(RdpdrCompanionChannel::new(CLIENT_NAME))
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

    // 取证：把真正 join 成功的静态通道逐条打出来，便于排查协商成功但零包问题。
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

/// 在超时与关闭取消信号双重保护下执行一步异步操作。
///
/// 单独抽出供 `reactivate_stage` 的读写步骤复用，也方便单测直接验证取消能立刻打断长等待。
pub(super) async fn await_cancellable_step<F, T>(
    timeout: Duration,
    close_rx: &mut watch::Receiver<bool>,
    fut: F,
) -> Result<T, StepAbort>
where
    F: std::future::Future<Output = T>,
{
    if *close_rx.borrow() {
        return Err(StepAbort::Cancelled);
    }
    tokio::select! {
        biased;
        _ = wait_for_close(close_rx) => Err(StepAbort::Cancelled),
        result = tokio::time::timeout(timeout, fut) => match result {
            Ok(value) => Ok(value),
            Err(_) => Err(StepAbort::Timeout),
        },
    }
}

/// 单步可取消等待的中止原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StepAbort {
    /// 收到会话关闭取消信号，立刻终止。
    Cancelled,
    /// 超出该步允许的等待上限。
    Timeout,
}

/// 跑完一次 Deactivation-Reactivation 序列，返回按新桌面尺寸重建的图像缓冲。
///
/// 读写两步均通过 [`await_cancellable_step`] 监听关闭取消信号：关闭卡顿会话时立刻中止，
/// 不会卡住 15 秒导致上层 `CLOSE_JOIN_TIMEOUT` 超时遗留游离 OS 线程。
#[allow(clippy::too_many_arguments)] // 重建激活需要同步更新连接句柄共享宽高与取消信号，拆分结构体反而增加样板
pub(super) async fn reactivate_stage(
    reader: &mut SessionReader,
    writes: &mpsc::Sender<Vec<u8>>,
    factory: &ConnectionActivationFactory,
    stage: &mut ActiveStage,
    width: &AtomicU16,
    height: &AtomicU16,
    close_rx: &mut watch::Receiver<bool>,
    host: &str,
) -> Result<DecodedImage, ()> {
    let mut sequence = factory.create();
    let mut buf = WriteBuf::new();

    loop {
        if *close_rx.borrow() {
            info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 重建激活收到关闭信号，中止");
            return Err(());
        }

        match sequence.connection_activation_state() {
            ConnectionActivationState::Finalized {
                desktop_size,
                share_id,
                enable_server_pointer,
                pointer_software_rendering,
                ..
            } => {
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

        let written = match await_cancellable_step(
            REACTIVATE_STEP_TIMEOUT,
            close_rx,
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
            Err(StepAbort::Cancelled) => {
                info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 重建激活等待读取时被关闭取消");
                return Err(());
            }
            Err(StepAbort::Timeout) => {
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
            match await_cancellable_step(WRITE_TIMEOUT, close_rx, writes.send(bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        "RDP 重建激活写入失败：写任务已退出，会话终止"
                    );
                    return Err(());
                }
                Err(StepAbort::Cancelled) => {
                    info!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        "RDP 重建激活等待写入时被关闭取消"
                    );
                    return Err(());
                }
                Err(StepAbort::Timeout) => {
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

    #[tokio::test]
    async fn reactivate_step_aborts_immediately_on_close_signal() {
        let (close_tx, mut close_rx) = watch::channel(false);
        let handle = tokio::spawn(async move {
            await_cancellable_step(
                Duration::from_secs(15),
                &mut close_rx,
                std::future::pending::<()>(),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = close_tx.send(true);
        let outcome = tokio::time::timeout(Duration::from_millis(200), handle)
            .await
            .expect("关闭信号必须在 200ms 内打断挂起步骤，不应等待 15s 超时")
            .expect("任务不应 panic");
        assert_eq!(outcome, Err(StepAbort::Cancelled));
    }
}
