//! `RdpConnection`：RDP 会话的建连、收帧、输入、缩放与断开。
//!
//! 建连已接 ironrdp 0.12 真协商：X.224 → 安全协议 → TLS → CredSSP（NLA）→ 能力交换 → 定稿。
//! 收帧与输入写入仍等 `ActiveStage` 接入（D-8），对外语义在这之前保持不变：
//! - [`RdpConnection::connect`]：完整跑完协商，失败带稳定错误码返回；
//! - [`RdpConnection::next_frame`]：按 `timeout` 等待，返回 `None` 表示这段时间没有新帧；
//! - [`RdpConnection::send_input`]：已接 `RdpInputEncoder`，事件先真实编码再等待写入；
//! - [`RdpConnection::resize`]、[`RdpConnection::close`]、[`RdpConnection::is_alive`]。
//!
//! 单用户本机工具：不校验证书链、不做 known_hosts，目标由调用方直接给。
//! 证书校验走 `ironrdp_tls::upgrade` 的默认策略（接受任意证书），与本机自签 RDP 服务一致。

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{info, warn};

use ironrdp_connector::ServerName;

use super::RdpConnectOptions;
use super::config::build_config;
use super::error::{
    RDP_CLOSED, RDP_CONNECT_FAILED, RDP_INPUT_FAILED, RDP_NEGOTIATION_FAILED, RDP_TLS_FAILED,
    RdpError,
};
use super::frame::{RdpFrame, clamp_desktop_size};
use crate::remote::REMOTE_LOG_TARGET;
use crate::remote::input::{RdpInputEncoder, RdpInputEvent};

/// 本地 socket 是否启用 Nagle 关闭：RDP 是交互流量，小包延迟优先。
const TCP_NO_DELAY: bool = true;

/// TLS 升级后的流类型要跨 `TcpStream` 与 `TlsStream<TcpStream>` 两种具体类型，用 trait object 擦除。
trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> AsyncReadWrite for T {}

/// 协商完成后留在手上的帧流。
///
/// 底层是 TLS 流；缓冲区里可能残留协商阶段多读的字节，D-8 收帧必须接着用这份 leftover。
type SessionFramed = ironrdp_tokio::TokioFramed<Box<dyn AsyncReadWrite>>;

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

/// 一条 RDP 连接。
///
/// 内部串行：所有方法都要 `&mut self`，调用方不能并发调用导致输入乱序。
pub struct RdpConnection {
    /// 目标主机名 / IP，只用于日志与协商。
    host: String,
    /// 目标端口，只用于日志。
    port: u16,
    /// 协商完成后的帧流；`close` 时取走。
    stream: Option<SessionFramed>,
    /// 键鼠编码器；按键状态与鼠标位置都保存在这里。
    encoder: RdpInputEncoder,
    /// 当前远端桌面宽度（已夹取、偶数对齐）。
    width: u16,
    /// 当前远端桌面高度（已夹取、偶数对齐）。
    height: u16,
    /// 最近一次产出的帧序号；`0` 表示还没出过帧。
    sequence: u64,
    /// 连接是否仍可用；对端关闭、协议终止或主动 `close` 都会置 `false`。
    alive: bool,
}

impl RdpConnection {
    /// 建连 + 协商。失败返回 [`RdpError`]。
    pub async fn connect(options: RdpConnectOptions) -> Result<Self, RdpError> {
        // rustls 的进程级 provider 只装一次，重复调用幂等；RDP TLS 握手前必须已装好。
        red_cell_common::tls::install_default_crypto_provider();

        let host = options.host.trim().to_owned();
        if host.is_empty() {
            return Err(RdpError::new(RDP_CONNECT_FAILED, "目标主机为空"));
        }
        let (width, height) = clamp_desktop_size(options.width, options.height);
        info!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            port = options.port,
            width,
            height,
            "RDP 开始建连"
        );

        let stream = TcpStream::connect((host.as_str(), options.port))
            .await
            .map_err(|error| RdpError::new(RDP_CONNECT_FAILED, format!("TCP 连接失败: {error}")))?;
        stream.set_nodelay(TCP_NO_DELAY).map_err(|error| {
            RdpError::new(RDP_CONNECT_FAILED, format!("设置 TCP_NODELAY 失败: {error}"))
        })?;
        let client_addr = stream.local_addr().map_err(|error| {
            RdpError::new(RDP_CONNECT_FAILED, format!("读取本端地址失败: {error}"))
        })?;

        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(width, height);

        // ① X.224 / 安全协议协商：`connect_begin` 跑到需要 TLS 升级的那一步为止。
        let mut framed = ironrdp_tokio::TokioFramed::new(stream);
        let mut connector = ironrdp_connector::ClientConnector::new(
            build_config(&options, width, height),
            client_addr,
        );
        let should_upgrade =
            ironrdp_tokio::connect_begin(&mut framed, &mut connector).await.map_err(|error| {
                RdpError::new(RDP_NEGOTIATION_FAILED, format!("RDP 协商起步失败: {error}"))
            })?;

        // ② TLS 升级。协商阶段多读的字节要原样带回去，不能丢，所以用 `into_inner()`。
        let (initial_stream, leftover) = framed.into_inner();
        let (tls_stream, tls_cert) = ironrdp_tls::upgrade(initial_stream, host.as_str())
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
            ServerName::new(host.clone()),
            server_public_key,
            None,
        )
        .await
        .map_err(|error| {
            RdpError::new(RDP_NEGOTIATION_FAILED, format!("RDP 协商定稿失败: {error}"))
        })?;

        let result = outcome.into_connected().map_err(|error| {
            RdpError::new(
                RDP_NEGOTIATION_FAILED,
                format!("连接定稿失败（服务端要求重定向，本机不跟随）: {error}"),
            )
        })?;

        info!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            port = options.port,
            share_id = result.share_id,
            io_channel_id = result.io_channel_id,
            width = result.desktop_size.width,
            height = result.desktop_size.height,
            "RDP 协商完成，等待首帧"
        );

        Ok(Self {
            host,
            port: options.port,
            stream: Some(upgraded_framed),
            encoder,
            width,
            height,
            sequence: 0,
            alive: true,
        })
    }

    /// 驱动协议直到有新帧或超时；返回 `None` 表示这段时间没有新帧（不是错误）。
    pub async fn next_frame(&mut self, timeout: Duration) -> Result<Option<RdpFrame>, RdpError> {
        if !self.alive {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        // 协商已连通但 ActiveStage 还没接（D-8）：这段时间不会有新帧，按超时返回 `None`。
        // 这里不做 `try_read` 探测——那会吞掉协议字节，流是否活着交给 D-8 的读取路径判断。
        if self.stream.is_none() {
            self.alive = false;
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        tokio::time::sleep(timeout).await;
        Ok(None)
    }

    /// 提交键鼠事件；内部串行，禁止并发调用乱序。事件类型复用 [`RdpInputEvent`]。
    pub async fn send_input(&mut self, events: &[RdpInputEvent]) -> Result<(), RdpError> {
        if !self.alive {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }

        self.encoder.set_viewport(self.width, self.height);
        let encoded = self
            .encoder
            .encode_events(events)
            .map_err(|message| RdpError::new(RDP_INPUT_FAILED, message))?;
        if encoded.is_empty() {
            // 坐标没变、重复按下同一键，ironrdp 状态机会去重，这是正常结果。
            return Ok(());
        }
        // 编码已完成，把 FastPath 输入写入帧流要等 ActiveStage 接入（D-8）。
        info!(
            target: REMOTE_LOG_TARGET,
            host = %self.host,
            count = encoded.len(),
            "RDP 输入已编码，等待写入"
        );
        Ok(())
    }

    /// 请求远端桌面改成指定尺寸。
    pub async fn resize(&mut self, width: u16, height: u16) -> Result<(), RdpError> {
        if !self.alive {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let (width, height) = clamp_desktop_size(width, height);
        self.width = width;
        self.height = height;
        self.encoder.set_viewport(width, height);
        info!(
            target: REMOTE_LOG_TARGET,
            host = %self.host,
            width,
            height,
            "RDP 桌面尺寸已更新"
        );
        Ok(())
    }

    /// 主动断开：关闭底层流并把连接标记为不可用。
    pub async fn close(mut self) -> Result<(), RdpError> {
        self.alive = false;
        if let Some(framed) = self.stream.take() {
            // 缓冲区里可能还有服务端字节，不能断言为空，所以用 `into_inner()`，
            // 绝不能用带 `debug_assert_eq!(leftover.len(), 0)` 的 `into_inner_no_leftover()`。
            let (mut inner, _leftover) = framed.into_inner();
            if let Err(error) = inner.shutdown().await {
                // 对端已经消失时 shutdown 也会报错，这里只留痕不改变结果。
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %self.host,
                    "RDP 关闭时 shutdown 失败: {error}"
                );
            }
        }
        info!(target: REMOTE_LOG_TARGET, host = %self.host, port = self.port, "RDP 连接已关闭");
        Ok(())
    }

    /// 连接是否仍可用。
    pub fn is_alive(&self) -> bool {
        self.alive
    }

    /// 最近一次产出的帧序号；`0` 表示还没出过帧。
    pub fn last_sequence(&self) -> u64 {
        self.sequence
    }
}

#[cfg(test)]
impl RdpConnection {
    /// 测试用占位连接：不碰网络，让离线用例能验证状态与编码路径。
    fn placeholder(alive: bool) -> Self {
        let (width, height) = clamp_desktop_size(1920, 1080);
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(width, height);
        Self {
            host: "127.0.0.1".to_owned(),
            port: 3389,
            stream: None,
            encoder,
            width,
            height,
            sequence: 0,
            alive,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_alive_starts_false_without_connection() {
        let connection = RdpConnection::placeholder(false);
        assert!(!connection.is_alive());
        assert_eq!(connection.last_sequence(), 0);
    }

    #[test]
    fn input_encoder_maps_known_key_and_rejects_unknown() {
        let mut connection = RdpConnection::placeholder(true);
        let pressed = [RdpInputEvent::Key { code: "KeyA".to_owned(), pressed: true }];
        let encoded =
            connection.encoder.encode_events(&pressed).expect("KeyA 属于白名单，应编码成功");
        assert!(!encoded.is_empty());

        let unknown = [RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: true }];
        assert!(connection.encoder.encode_events(&unknown).is_err());
    }

    #[tokio::test]
    async fn next_frame_without_stream_reports_closed() {
        let mut connection = RdpConnection::placeholder(true);
        let error = connection
            .next_frame(Duration::from_millis(1))
            .await
            .expect_err("没有底层流应报 RDP_CLOSED");
        assert_eq!(error.code(), RDP_CLOSED);
        assert!(!connection.is_alive());
    }

    #[tokio::test]
    async fn send_input_after_close_is_rejected() {
        let mut connection = RdpConnection::placeholder(false);
        let error = connection
            .send_input(&[RdpInputEvent::MouseMove { x: 1, y: 2 }])
            .await
            .expect_err("已关闭的连接不应接受输入");
        assert_eq!(error.code(), RDP_CLOSED);
    }
}
