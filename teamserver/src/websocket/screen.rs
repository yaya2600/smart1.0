//! 实时屏幕 WebSocket 端点（S9）：`GET /ws/screen/{agent_id}`。
//!
//! 单机单用户模式下没有身份鉴权：端点只服务本机，进程内不存在第二个
//! 用户。首帧仍要求一条 `{"type":"auth"}` 握手 JSON，用来确认对端说的是
//! 屏幕流协议，而不是误连上来的普通 WebSocket 客户端。
//!
//! 认证通过后先发一条 `meta` 文本帧，之后每帧屏幕数据用二进制帧直推：
//! `[1 字节标志][H.264 Annex-B 负载]`。标志位 bit0 表示关键帧，前端据此
//! 构造 WebCodecs 的 `EncodedVideoChunk.type`，无需自己解析 NAL 单元。
//!
//! 帧来源是 [`ScreenFrameHub`] 的全局单例，与 2590 回调处理器共用同一份
//! 队列；订阅句柄随连接结束自动释放，不需要显式退订。

use std::time::Duration;

use axum::Json;
use axum::extract::ws::{CloseFrame, Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::time::timeout;
use tracing::{debug, info, warn};

use super::connection::LOCAL_OPERATOR_NAME;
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

/// WebSocket 关闭码 4402：首帧不是合法的握手 JSON。
///
/// 4400-4999 是协议允许的应用自定义关闭码。
const CLOSE_CODE_PROTOCOL_ERROR: u16 = 4402;

/// 客户端首帧握手消息。
///
/// 单机单用户模式下没有凭据字段；保留结构体是为了校验 `type` 并让
/// 反序列化容忍前端顺手带来的额外字段。
#[derive(Debug, serde::Deserialize)]
struct ScreenAuthFrame {
    /// 消息类型，必须是 `auth`。
    #[serde(rename = "type")]
    kind: String,
}

/// 处理 `/ws/screen/{agent_id}` 的升级请求。
///
/// `agent_id` 接受十六进制（可带 `0x` 前缀），与 REST 的 agent 路径一致。
pub async fn screen_ws_handler(
    State(_state): State<TeamserverState>,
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
        .on_upgrade(move |socket| run_screen_socket(socket, agent_id))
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
async fn run_screen_socket(mut socket: WebSocket, agent_id: u32) {
    // 单机单用户：首帧只做协议握手校验，通过后就没有身份概念了。
    if !authenticate_screen_socket(&mut socket).await {
        return;
    }
    let username = LOCAL_OPERATOR_NAME;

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

/// 校验首帧握手消息；成功返回 `true`。
///
/// 单机单用户模式下没有凭据可校验，这里只确认首帧是文本 JSON 且
/// `type == "auth"`，避免普通 WebSocket 客户端误连后白占一帧读取任务。
/// 任何不合法输入都按协议错误关闭连接。
async fn authenticate_screen_socket(socket: &mut WebSocket) -> bool {
    let frame = match timeout(SCREEN_AUTH_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(WsMessage::Text(text)))) => text,
        Ok(Some(Ok(WsMessage::Close(_))) | None) => {
            debug!("screen websocket closed before handshake");
            return false;
        }
        Ok(Some(Ok(other))) => {
            warn!(frame = ?other, "screen websocket requires a text handshake frame");
            reject_screen_socket(
                socket,
                CLOSE_CODE_PROTOCOL_ERROR,
                "AUTH_REQUIRED",
                "首帧必须是 auth JSON",
            )
            .await;
            return false;
        }
        Ok(Some(Err(error))) => {
            debug!(%error, "screen websocket receive failed during handshake");
            return false;
        }
        Err(_) => {
            warn!(
                timeout_secs = SCREEN_AUTH_TIMEOUT.as_secs(),
                "screen websocket handshake timed out"
            );
            reject_screen_socket(socket, CLOSE_CODE_PROTOCOL_ERROR, "AUTH_TIMEOUT", "握手超时")
                .await;
            return false;
        }
    };

    let parsed: ScreenAuthFrame = match serde_json::from_str(frame.as_str()) {
        Ok(value) => value,
        Err(error) => {
            debug!(%error, "screen websocket handshake frame is not valid JSON");
            reject_screen_socket(
                socket,
                CLOSE_CODE_PROTOCOL_ERROR,
                "INVALID_AUTH_FRAME",
                "握手消息不是合法 JSON",
            )
            .await;
            return false;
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
        return false;
    }

    true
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
