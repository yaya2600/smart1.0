//! 屏幕流回环 WebSocket 代理（S10）。
//!
//! 为什么需要它：WebView2 的 `new WebSocket()` 既不能设置自定义请求头，
//! 也不能关闭 TLS 证书校验。teamserver 在开发/自签部署下用的是现场生成的
//! 自签证书，浏览器直连 `wss://127.0.0.1:40056/ws/screen/...` 必然握手失败。
//!
//! 做法：master 在 `127.0.0.1:0` 上开一个**一次性**端口的 WebSocket，
//! 浏览器连本机；Rust 侧用 API key 连 teamserver 的屏幕端点，然后把
//! 文本/二进制帧双向原样搬运。码流仍是二进制帧，不经过 base64，也不新增
//! 每帧的 Tauri 事件。
//!
//! 端口在第一次 accept 后立刻关闭，进程退出或页面切走即释放，不常驻。

use std::sync::Arc;
use std::time::Duration;

use futures_util::Sink;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tauri::State;
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{Connector, connect_async_tls_with_config};
use tracing::{debug, info, warn};

use crate::api::ConnectionState;

/// 回环监听地址：只绑本机，端口交给系统分配，避免固定端口冲突。
const LOOPBACK_BIND_ADDR: &str = "127.0.0.1:0";

/// 等待浏览器连上回环端口的超时。
///
/// 前端在拿到端口后立即 `new WebSocket()`；超过 10 秒说明页面已经放弃，
/// 此时继续占着监听端口没有意义。
const BROWSER_ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);

/// 连接 teamserver 屏幕端点的超时。
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 返回给前端的回环端点。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenProxyEndpoint {
    /// 浏览器应连接的 `ws://127.0.0.1:{port}/` 端口。
    pub port: u16,
}

/// 打开一次屏幕流回环代理，返回浏览器应连接的端口。
///
/// 每调用一次只服务一条浏览器连接；页面断开后端口随即释放。
#[tauri::command]
pub async fn screen_ws_open(
    state: State<'_, ConnectionState>,
    agent_id: String,
) -> Result<ScreenProxyEndpoint, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let upstream_url = screen_ws_url(&config.base_url, &agent_id)?;

    let listener = TcpListener::bind(LOOPBACK_BIND_ADDR)
        .await
        .map_err(|error| format!("无法绑定屏幕回环端口：{error}"))?;
    let port =
        listener.local_addr().map_err(|error| format!("无法读取屏幕回环端口：{error}"))?.port();

    let api_key = config.api_key;
    tauri::async_runtime::spawn(async move {
        if let Err(error) = run_proxy_once(listener, upstream_url, api_key).await {
            warn!(%error, "屏幕回环代理结束");
        }
    });

    info!(port, %agent_id, "屏幕回环代理已启动");
    Ok(ScreenProxyEndpoint { port })
}

/// 把 teamserver 的 HTTP 基础地址换算成屏幕 WebSocket 地址。
///
/// `agent_id` 只允许十六进制字符（可带 `0x`），防止把任意路径拼进上游 URL。
fn screen_ws_url(base_url: &str, agent_id: &str) -> Result<String, String> {
    let base = base_url.trim().trim_end_matches('/');
    let websocket_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if base.starts_with("wss://") || base.starts_with("ws://") {
        base.to_string()
    } else {
        return Err(format!("无法识别的 teamserver 地址：{base_url}"));
    };

    let trimmed = agent_id.trim();
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(format!("agent id 必须是十六进制：{agent_id}"));
    }

    Ok(format!("{websocket_base}/ws/screen/{digits}"))
}

/// 服务一次浏览器连接：接受握手 → 连上游 → 双向搬运。
async fn run_proxy_once(
    listener: TcpListener,
    upstream_url: String,
    api_key: String,
) -> Result<(), String> {
    let (browser_stream, browser_peer) = timeout(BROWSER_ACCEPT_TIMEOUT, listener.accept())
        .await
        .map_err(|_| "等待浏览器连接屏幕回环端口超时".to_string())?
        .map_err(|error| format!("接受浏览器连接失败：{error}"))?;

    // 端口只服务一次：立刻释放监听，避免残留端口被别的本机进程连上。
    drop(listener);
    info!(%browser_peer, "屏幕回环代理已接受浏览器连接");

    let mut browser = tokio_tungstenite::accept_async(browser_stream)
        .await
        .map_err(|error| format!("浏览器 WebSocket 握手失败：{error}"))?;

    let mut upstream = connect_upstream(&upstream_url, &api_key).await?;

    // 上游认证必须在任何帧之前发出；teamserver 要求首帧就是 auth JSON。
    let auth = serde_json::json!({ "type": "auth", "api_key": api_key }).to_string();
    upstream
        .send(WsMessage::Text(auth.into()))
        .await
        .map_err(|error| format!("发送屏幕认证帧失败：{error}"))?;

    let mut upstream_frames: u64 = 0;
    let mut upstream_bytes: u64 = 0;

    loop {
        tokio::select! {
            browser_message = browser.next() => {
                match browser_message {
                    Some(Ok(WsMessage::Text(text))) => {
                        if !forward(&mut upstream, WsMessage::Text(text), "browser->teamserver").await {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        if !forward(&mut upstream, WsMessage::Binary(bytes), "browser->teamserver").await {
                            break;
                        }
                    }
                    // Ping/Pong 由各自 WebSocket 实现自动应答，不需要手工搬运。
                    Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
                    Some(Ok(WsMessage::Close(frame))) => {
                        // 先按协议告诉 teamserver 主动收尾，再转发关闭帧。
                        let close_text = serde_json::json!({ "type": "close" }).to_string();
                        let _ = upstream.send(WsMessage::Text(close_text.into())).await;
                        let _ = upstream.send(WsMessage::Close(frame)).await;
                        break;
                    }
                    Some(Err(error)) => {
                        debug!(%error, "浏览器侧屏幕 WebSocket 读取出错");
                        break;
                    }
                    None => {
                        debug!("浏览器侧屏幕 WebSocket 已关闭");
                        break;
                    }
                }
            }
            upstream_message = upstream.next() => {
                match upstream_message {
                    Some(Ok(WsMessage::Text(text))) => {
                        if !forward(&mut browser, WsMessage::Text(text), "teamserver->browser").await {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        upstream_frames += 1;
                        upstream_bytes += bytes.len() as u64;
                        if !forward(&mut browser, WsMessage::Binary(bytes), "teamserver->browser").await {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
                    Some(Ok(WsMessage::Close(frame))) => {
                        let _ = browser.send(WsMessage::Close(frame)).await;
                        break;
                    }
                    Some(Err(error)) => {
                        debug!(%error, "teamserver 侧屏幕 WebSocket 读取出错");
                        break;
                    }
                    None => {
                        debug!("teamserver 侧屏幕 WebSocket 已关闭");
                        break;
                    }
                }
            }
        }
    }

    info!(upstream_frames, upstream_bytes, "屏幕回环代理已结束");
    Ok(())
}

/// 连接 teamserver 屏幕端点；`wss://` 使用关闭证书校验的 rustls 配置。
async fn connect_upstream(
    url: &str,
    _api_key: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    String,
> {
    let request = url
        .to_string()
        .into_client_request()
        .map_err(|error| format!("构造屏幕 WebSocket 请求失败：{error}"))?;

    // 只有 wss 才需要 TLS 连接器；ws 走明文，传 None 让底层用默认实现。
    let connector = if url.starts_with("wss://") {
        let config = no_verify_client_config()?;
        Some(Connector::Rustls(Arc::new(config)))
    } else {
        None
    };

    let connect = connect_async_tls_with_config(request, None, false, connector);
    let (socket, response) = timeout(UPSTREAM_CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| "连接 teamserver 屏幕端点超时".to_string())?
        .map_err(|error| format!("连接 teamserver 屏幕端点失败：{error}"))?;

    debug!(status = response.status().as_u16(), %url, "屏幕上游握手完成");
    Ok(socket)
}

/// 构造「不校验证书链与主机名」的 rustls 配置。
///
/// teamserver 使用现场生成的自签证书，master 的 REST 代理同样关闭了校验
/// （见 `api.rs` 的 `build_client`）。生产环境应换成固定证书指纹校验。
fn no_verify_client_config() -> Result<rustls::ClientConfig, String> {
    let provider = rustls::crypto::ring::default_provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("初始化 TLS 协议版本失败：{error}"))?;

    Ok(builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoCertificateVerification::new()))
        .with_no_client_auth())
}

/// 无条件接受任意服务端证书的校验器。
///
/// 仅用于自签部署；签名验证仍交给 rustls 的默认算法，避免连 TLS 完整性
/// 都一起关掉。
#[derive(Debug)]
struct NoCertificateVerification {
    /// rustls 支持的签名算法集合，用于校验握手签名。
    algorithms: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl NoCertificateVerification {
    fn new() -> Self {
        Self {
            algorithms: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        }
    }
}

impl rustls::client::danger::ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// 把一帧转发给另一端；失败只记日志并返回 false，由调用方结束循环。
async fn forward<S>(target: &mut S, message: WsMessage, direction: &str) -> bool
where
    S: Sink<WsMessage> + Unpin,
    S::Error: std::fmt::Display,
{
    if let Err(error) = target.send(message).await {
        debug!(%error, direction, "屏幕帧转发失败");
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HTTP 基础地址要正确换算成 WebSocket 地址。
    #[test]
    fn builds_websocket_url_from_http_base() {
        assert_eq!(
            screen_ws_url("https://127.0.0.1:40056/", "0012ab34").expect("应能换算"),
            "wss://127.0.0.1:40056/ws/screen/0012ab34"
        );
        assert_eq!(
            screen_ws_url("http://127.0.0.1:40056", "0x0012ab34").expect("应能换算"),
            "ws://127.0.0.1:40056/ws/screen/0012ab34"
        );
    }

    /// 非十六进制的 agent id 必须拒绝，不能拼进上游路径。
    #[test]
    fn rejects_non_hex_agent_id() {
        assert!(screen_ws_url("https://127.0.0.1:40056", "../agents").is_err());
        assert!(screen_ws_url("https://127.0.0.1:40056", "").is_err());
    }

    /// 无法识别的协议前缀必须报错，而不是静默拼出错误 URL。
    #[test]
    fn rejects_unknown_scheme() {
        assert!(screen_ws_url("127.0.0.1:40056", "0012ab34").is_err());
    }
}
