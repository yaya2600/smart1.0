//! NDJSON WebSocket endpoint for `red-cell-cli session` mode (`GET /api/v1/ws`).
//!
//! 单机单用户模式下不再校验凭据：连接建立后每个文本帧按一条 JSON 命令
//! 解析，并通过 [`crate::api::api_routes`] 派发，行为与 REST 面一致。

use std::net::SocketAddr;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::response::IntoResponse;
use serde_json::Value;
use tracing::instrument;

use crate::MAX_AGENT_MESSAGE_LEN;
use crate::api::{api_routes, session_api_dispatch_line};
use crate::app::TeamserverState;

/// Maximum session WebSocket message size accepted by the teamserver.
///
/// Matches `MAX_AGENT_MESSAGE_LEN` (the REST API body limit) so that session
/// mode can carry the same payloads as the REST surface — in particular
/// `agent.upload` bodies that contain base64 file content.
pub(crate) const SESSION_MAX_MESSAGE_SIZE: usize = MAX_AGENT_MESSAGE_LEN;

/// WebSocket upgrade handler for `/api/v1/ws`.
///
/// 每个入站文本消息解析为 JSON，派发到 REST 路由，并回一条 NDJSON 行。
#[instrument(skip_all, fields(peer = %addr))]
pub(crate) async fn session_ws_handler(
    State(state): State<TeamserverState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let client_ip = addr;
    let state_for_socket = state.clone();

    let max_msg = state.session_ws_max_message_size.unwrap_or(SESSION_MAX_MESSAGE_SIZE);
    ws.max_message_size(max_msg).on_upgrade(move |socket| async move {
        run_session_socket(socket, state_for_socket, client_ip).await;
    })
}

async fn run_session_socket(
    mut socket: WebSocket,
    state: TeamserverState,
    client_ip: SocketAddr,
) {
    let app = api_routes(state.api.clone()).with_state(state);

    loop {
        let msg = match socket.recv().await {
            Some(m) => m,
            None => break,
        };

        let text = match msg {
            Ok(Message::Text(t)) => t.to_string(),
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(p)) => {
                let _ = socket.send(Message::Pong(p)).await;
                continue;
            }
            Ok(Message::Pong(_)) | Ok(Message::Binary(_)) => continue,
            Err(_) => break,
        };

        let line = text.trim();
        if line.is_empty() {
            continue;
        }

        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                let err_line = serde_json::json!({
                    "ok": false,
                    "cmd": "",
                    "error": "INVALID_JSON",
                    "message": e.to_string(),
                });
                if socket.send(Message::Text(err_line.to_string().into())).await.is_err() {
                    break;
                }
                continue;
            }
        };

        let cmd = value.get("cmd").and_then(|c| c.as_str()).unwrap_or("").to_owned();

        let out = session_api_dispatch_line(&app, &cmd, &value, client_ip).await;

        if socket.send(Message::Text(out.into())).await.is_err() {
            break;
        }
    }
}
