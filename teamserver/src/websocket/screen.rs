//! 实时屏幕 WebSocket 端点（S9）：`GET /ws/screen/{agent_id}`。
//!
//! 鉴权放在**首帧 JSON**里，而不是 HTTP 请求头：master 跑在 Tauri 的
//! WebView2 中，浏览器原生 `new WebSocket()` 不支持自定义请求头，令牌
//! 只能走首帧。令牌也不放 URL 查询参数，避免进入访问日志与浏览器历史。
//!
//! 认证通过后先发一条 `meta` 文本帧，之后每帧屏幕数据用二进制帧直推：
//! `[1 字节标志][H.264 Annex-B 负载]`。标志位 bit0 表示关键帧，前端据此
//! 构造 WebCodecs 的 `EncodedVideoChunk.type`，无需自己解析 NAL 单元。
//!
//! 帧来源是 [`ScreenFrameHub`] 的全局单例，与 2590 回调处理器共用同一份
//! 队列；订阅句柄随连接结束自动释放，不需要显式退订。

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ws::{CloseFrame, Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::app::TeamserverState;
use crate::screen_stream::ScreenFrameHub;

/// 首帧认证的最长等待时间。
///
/// 取 5 秒与操作员 `/havoc` 通道保持一致：连上却不认证的连接不应长期占用
/// 文件描述符与任务。
const SCREEN_AUTH_TIMEOUT: Duration = Duration::from_secs(5);

/// 客户端上行消息的大小上限（字节）。
///
/// 客户端只会发认证、关键帧请求这类小 JSON；4 KiB 足够，同时防止误把
/// 文件内容当命令发上来。
const SCREEN_CLIENT_MAX_MESSAGE_SIZE: usize = 4 * 1024;

/// 屏幕 WebSocket 协议版本，写进 `meta` 供前端判断兼容性。
const SCREEN_WS_PROTOCOL_VERSION: u8 = 1;

/// 每个二进制帧前面的标志字节数。
const SCREEN_FRAME_PREFIX_LEN: usize = 1;

/// 二进制帧标志位 bit0：该帧是关键帧（IDR，可独立解码）。
const SCREEN_FRAME_FLAG_KEYFRAME: u8 = 0b0000_0001;

/// WebSocket 关闭码 4401：首帧认证失败或令牌过期。
///
/// 4400-4999 是协议允许的应用自定义关闭码。
const CLOSE_CODE_UNAUTHORIZED: u16 = 4401;

/// WebSocket 关闭码 4402：首帧不是合法的认证 JSON。
const CLOSE_CODE_PROTOCOL_ERROR: u16 = 4402;

/// 客户端首帧认证消息。
#[derive(Debug, serde::Deserialize)]
struct ScreenAuthFrame {
    /// 消息类型，必须是 `auth`。
    #[serde(rename = "type")]
    kind: String,
    /// `POST /api/v1/auth/login` 返回的会话令牌（与 `api_key` 二选一）。
    #[serde(default)]
    token: Option<String>,
    /// profile `Api` 块里的静态 API key（与 `token` 二选一）。
    ///
    /// master 的 Tauri 客户端只持有 API key，不保存操作员密码；允许用它
    /// 建立屏幕订阅，屏幕页才能做到「打开即看」。
    #[serde(default)]
    api_key: Option<String>,
}

/// 处理 `/ws/screen/{agent_id}` 的升级请求。
///
/// `agent_id` 接受十六进制（可带 `0x` 前缀），与 REST 的 agent 路径一致。
pub async fn screen_ws_handler(
    State(state): State<TeamserverState>,
    Path(agent_id): Path<String>,
    websocket: WebSocketUpgrade,
) -> Response {
    let Some(agent_id) = parse_screen_agent_id(&agent_id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "INVALID_AGENT_ID",
                "message": "agent_id 必须是十六进制 32 位整数",
            })),
        )
            .into_response();
    };

    websocket
        .max_message_size(SCREEN_CLIENT_MAX_MESSAGE_SIZE)
        .on_upgrade(move |socket| run_screen_socket(socket, state, agent_id))
        .into_response()
}

/// 解析路径里的 agent id（十六进制，允许 `0x` 前缀）。
fn parse_screen_agent_id(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    u32::from_str_radix(digits, 16).ok()
}

/// 单个屏幕订阅连接的完整生命周期。
async fn run_screen_socket(mut socket: WebSocket, state: TeamserverState, agent_id: u32) {
    let Some(username) = authenticate_screen_socket(&mut socket, &state).await else {
        return;
    };

    // 全局通道与 2590 回调共用同一份队列；用局部实例会收不到任何帧。
    let hub = ScreenFrameHub::global();
    let mut subscription = hub.subscribe(agent_id);

    // 首条文本帧描述流参数。宽高由解码器从首个关键帧的 SPS 中解析，
    // 阶段 1a 的帧头不携带尺寸，避免多一份需要同步的元数据。
    let meta = json!({
        "type": "meta",
        "protocol": SCREEN_WS_PROTOCOL_VERSION,
        "codec": "h264",
        "format": "annexb",
        "frame_prefix_bytes": SCREEN_FRAME_PREFIX_LEN,
        "keyframe_flag": true,
    });
    if socket.send(WsMessage::Text(meta.to_string().into())).await.is_err() {
        debug!(%agent_id, "screen websocket closed before meta could be sent");
        return;
    }

    info!(%agent_id, %username, "screen websocket streaming started");

    loop {
        tokio::select! {
            // 屏幕帧：容量 2 的广播环，慢客户端会先收到 Lagged 再拿到最新帧。
            frame = subscription.recv() => {
                let Some(frame) = frame else {
                    break;
                };
                let mut wire = Vec::with_capacity(SCREEN_FRAME_PREFIX_LEN + frame.payload.len());
                wire.push(if frame.flags.is_keyframe() { SCREEN_FRAME_FLAG_KEYFRAME } else { 0 });
                wire.extend_from_slice(&frame.payload);
                if socket.send(WsMessage::Binary(wire.into())).await.is_err() {
                    debug!(%agent_id, "screen websocket send failed; closing");
                    break;
                }
            }
            // 客户端控制消息：ping/pong 与可选的关闭请求。
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        if handle_client_text(&text, agent_id) {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        if socket.send(WsMessage::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        debug!(%agent_id, "screen websocket closed by peer");
                        break;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        debug!(%agent_id, %error, "screen websocket receive failed");
                        break;
                    }
                }
            }
        }
    }

    let stats = hub.stats(agent_id);
    info!(
        %agent_id,
        %username,
        published = stats.published_frames,
        dropped_lagged = stats.dropped_lagged,
        "screen websocket streaming stopped"
    );
    // `subscription` 在此处随函数返回 drop，广播接收端释放，订阅者计数归零（T4.5）。
}

/// 校验首帧认证消息；成功返回操作员用户名（API key 分支返回 key 名称）。
async fn authenticate_screen_socket(
    socket: &mut WebSocket,
    state: &TeamserverState,
) -> Option<String> {
    let frame = match timeout(SCREEN_AUTH_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(WsMessage::Text(text)))) => text,
        Ok(Some(Ok(WsMessage::Close(_))) | None) => {
            debug!("screen websocket closed before authentication");
            return None;
        }
        Ok(Some(Ok(other))) => {
            warn!(frame = ?other, "screen websocket requires a text auth frame");
            reject_screen_socket(
                socket,
                CLOSE_CODE_PROTOCOL_ERROR,
                "AUTH_REQUIRED",
                "首帧必须是 auth JSON",
            )
            .await;
            return None;
        }
        Ok(Some(Err(error))) => {
            debug!(%error, "screen websocket receive failed during authentication");
            return None;
        }
        Err(_) => {
            warn!(
                timeout_secs = SCREEN_AUTH_TIMEOUT.as_secs(),
                "screen websocket authentication timed out"
            );
            reject_screen_socket(socket, CLOSE_CODE_UNAUTHORIZED, "AUTH_TIMEOUT", "认证超时").await;
            return None;
        }
    };

    let parsed: ScreenAuthFrame = match serde_json::from_str(frame.as_str()) {
        Ok(value) => value,
        Err(error) => {
            debug!(%error, "screen websocket auth frame is not valid JSON");
            reject_screen_socket(
                socket,
                CLOSE_CODE_PROTOCOL_ERROR,
                "INVALID_AUTH_FRAME",
                "认证消息不是合法 JSON",
            )
            .await;
            return None;
        }
    };

    if parsed.kind != "auth" {
        reject_screen_socket(
            socket,
            CLOSE_CODE_PROTOCOL_ERROR,
            "AUTH_REQUIRED",
            "首帧类型必须是 auth",
        )
        .await;
        return None;
    }

    // 优先用操作员会话令牌；没有令牌时再看静态 API key。
    // master 走 API key 分支：它不需要保存操作员密码，连接配置里的
    // API key 本来就已经用于 REST 代理。
    if let Some(token) = parsed.token.filter(|token| !token.is_empty()) {
        let Some(session) = state.auth.session_for_token(&token).await else {
            warn!("screen websocket rejected an unknown session token");
            reject_screen_socket(socket, CLOSE_CODE_UNAUTHORIZED, "UNAUTHORIZED", "会话令牌无效")
                .await;
            return None;
        };

        // `session_for_token` 只做恒定时间查找，不校验过期；必须显式补齐，
        // 否则过期令牌会被当成永久有效凭证。
        if session.expiry_at(Instant::now(), &state.auth.session_policy()).is_some() {
            warn!(username = %session.username, "screen websocket rejected an expired session token");
            reject_screen_socket(socket, CLOSE_CODE_UNAUTHORIZED, "UNAUTHORIZED", "会话令牌已过期")
                .await;
            return None;
        }

        return Some(session.username);
    }

    if let Some(api_key) = parsed.api_key.filter(|key| !key.is_empty()) {
        match state.api.authenticate_api_key_value(&api_key).await {
            Ok(identity) => {
                info!(
                    key_id = %identity.key_id,
                    role = ?identity.role,
                    "screen websocket authenticated with api key"
                );
                return Some(identity.key_id);
            }
            Err(error) => {
                // `ApiAuthError` 的 Display 只描述错误类型，不会带出 key 本身。
                warn!(%error, "screen websocket rejected api key");
                reject_screen_socket(
                    socket,
                    CLOSE_CODE_UNAUTHORIZED,
                    "UNAUTHORIZED",
                    "API key 无效或已触发限流",
                )
                .await;
                return None;
            }
        }
    }

    reject_screen_socket(socket, CLOSE_CODE_UNAUTHORIZED, "UNAUTHORIZED", "缺少会话令牌或 API key")
        .await;
    None
}

/// 先回一条错误文本帧，再用指定关闭码关闭连接。
async fn reject_screen_socket(socket: &mut WebSocket, code: u16, error: &str, message: &str) {
    let payload = json!({
        "type": "error",
        "error": error,
        "message": message,
    });
    if let Err(send_error) = socket.send(WsMessage::Text(payload.to_string().into())).await {
        debug!(%send_error, "screen websocket failed to send auth error");
        return;
    }
    if let Err(close_error) =
        socket.send(WsMessage::Close(Some(CloseFrame { code, reason: message.into() }))).await
    {
        debug!(%close_error, "screen websocket failed to send close frame");
    }
}

/// 处理客户端文本消息；返回 `true` 表示应关闭连接。
fn handle_client_text(text: &str, agent_id: u32) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        debug!(%agent_id, "screen websocket ignored a non-JSON client frame");
        return false;
    };

    match value.get("type").and_then(Value::as_str) {
        // 只在进程级表里登记一次请求，不阻塞 WS 读循环、不碰网络；
        // 真正的 IDR 数据报由 UDP 循环在下一拍取走后发出。
        Some("request_keyframe") => {
            ScreenFrameHub::global().request_keyframe(agent_id);
            debug!(%agent_id, "screen websocket registered an idr request");
            false
        }
        Some("close") => true,
        Some(other) => {
            debug!(%agent_id, kind = other, "screen websocket ignored an unknown client message");
            false
        }
        None => false,
    }
}
