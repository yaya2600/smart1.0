//! `RdpConnection`：RDP 会话的建连、收帧、输入、缩放与断开。
//!
//! 骨架阶段各方法的对外语义已经固定，替换内部实现时命令层不用改：
//! - [`RdpConnection::connect`]：TCP 建连真实执行，协商在下一版接入；
//! - [`RdpConnection::next_frame`]：按 `timeout` 等待，返回 `None` 表示这段时间没有新帧；
//! - [`RdpConnection::send_input`]：已接 `RdpInputEncoder`，事件先真实编码再发送；
//! - [`RdpConnection::resize`]、[`RdpConnection::close`]、[`RdpConnection::is_alive`]。
//!
//! 单用户本机工具：不校验书链、不做 known_hosts，目标由调用方直接给。

use std::io;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tracing::{info, warn};

use super::RdpConnectOptions;
use super::error::{RDP_CLOSED, RDP_CONNECT_FAILED, RDP_INPUT_FAILED, RDP_IO_ERROR, RdpError};
use super::frame::{RdpFrame, clamp_desktop_size};
use crate::remote::REMOTE_LOG_TARGET;
use crate::remote::input::{RdpInputEncoder, RdpInputEvent};

/// 本地 socket 是否启用 Nagle 关闭：RDP 是交互流量，小包延迟优先。
const TCP_NO_DELAY: bool = true;
/// 探测对端是否关闭时读的字节数：只判断可读性，不解析内容。
const PROBE_BYTES: usize = 1;

/// 一条 RDP 连接。
///
/// 内部串行：所有方法都要 `&mut self`，调用方不能并发调用导致输入乱序。
pub struct RdpConnection {
    /// 目标主机名 / IP，只用于日志与协商。
    host: String,
    /// 目标端口，只用于日志。
    port: u16,
    /// 已连通的 TCP 流；`close` 时取走。
    stream: Option<TcpStream>,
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
    /// 建连 + 协商 + 首次绘制就绪。失败返回 [`RdpError`]。
    ///
    /// 骨架阶段只完成 TCP 建连与输入编码器初始化；RDP 协商与首帧在下一版接入。
    pub async fn connect(options: RdpConnectOptions) -> Result<Self, RdpError> {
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

        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(width, height);
        info!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            port = options.port,
            "RDP TCP 已连通，等待协商"
        );

        Ok(Self {
            host,
            port: options.port,
            stream: Some(stream),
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

        // 先探一下对端是否已经关闭：TCP 可读且读到 0 字节就是 FIN。
        let probe = self.stream.as_ref().map(|stream| {
            let mut buffer = [0u8; PROBE_BYTES];
            stream.try_read(&mut buffer)
        });
        match probe {
            Some(Ok(0)) => {
                self.alive = false;
                return Err(RdpError::new(RDP_CLOSED, "对端已关闭连接"));
            }
            // 骨架阶段还不会解析字节；读到内容说明链路活着，直接丢弃。
            Some(Ok(_)) => {}
            Some(Err(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
            Some(Err(error)) => {
                self.alive = false;
                return Err(RdpError::new(RDP_IO_ERROR, format!("读取 RDP 流失败: {error}")));
            }
            None => {
                self.alive = false;
                return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
            }
        }

        // 协商未接：按调用方给的超时等待，语义上等价于「这段时间没有新帧」。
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
        // 骨架阶段：编码已完成，把 FastPath 输入写入流在下一版接入。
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

    /// 主动断开：关闭 socket 并把连接标记为不可用。
    pub async fn close(mut self) -> Result<(), RdpError> {
        self.alive = false;
        if let Some(mut stream) = self.stream.take()
            && let Err(error) = stream.shutdown().await
        {
            // 对端已经消失时 shutdown 也会报错，这里只留痕不改变结果。
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %self.host,
                "RDP 关闭时 shutdown 失败: {error}"
            );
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
