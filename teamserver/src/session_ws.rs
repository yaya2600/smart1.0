//! NDJSON WebSocket endpoint for `red-cell-cli session` mode (`GET /api/v1/ws`).
//!
//! Authenticated by the same `x-api-key` middleware as other REST routes; each
//! inbound text frame is treated as one JSON command and dispatched through
//! [`crate::api::api_routes`] so behaviour matches the REST API surface.

use std::net::SocketAddr;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use serde_json::Value;
use tracing::instrument;

use crate::MAX_AGENT_MESSAGE_LEN;
use crate::api::session::SessionCredential;
use crate::api::{api_routes, extract_api_key, session_api_dispatch_line};
use crate::app::TeamserverState;
use crate::rbac::{SESSION_TOKEN_HEADER, session_token as extract_session_token};

/// Maximum session WebSocket message size accepted by the teamserver.
///
/// Matches `MAX_AGENT_MESSAGE_LEN` (the REST API body limit) so that session
/// mode can carry the same payloads as the REST surface — in particular
/// `agent.upload` bodies that contain base64 file content.
pub(crate) const SESSION_MAX_MESSAGE_SIZE: usize = MAX_AGENT_MESSAGE_LEN;

/// WebSocket upgrade handler for `/api/v1/ws`.
///
/// Requires a valid `x-api-key` (or `Authorization: Bearer`) header; the
/// middleware runs before this handler. Each inbound text message is parsed as
/// JSON, dispatched to the REST router, and answered with one NDJSON line.
#[instrument(skip_all, fields(peer = %addr))]
pub(crate) async fn session_ws_handler(
    State(state): State<TeamserverState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    // Re-read the presented credential for per-command REST dispatches (middleware
    // already validated the key before this handler runs). A CLI client presents a
    // static `x-api-key`; the master UI presents an operator session token issued by
    // `POST /auth/login`, which the REST middleware accepts as well.
    let credential = match extract_api_key(&headers) {
        Ok(key) => SessionCredential::ApiKey(key),
        Err(_) => {
            // gitleaks:allow - 这里只做头部到字符串的转换，不记录任何密钥。
            let presented = match extract_session_token(&headers) {
                Ok(token) => SessionCredential::Session(token),
                Err(error) => {
                    tracing::debug!(%error, "session websocket rejected: no valid credential");
                    return axum::http::StatusCode::UNAUTHORIZED.into_response();
                }
            };
            let _ = SESSION_TOKEN_HEADER;
            presented
        }
    };

    let client_ip = addr;
    let state_for_socket = state.clone();

    let max_msg = state.session_ws_max_message_size.unwrap_or(SESSION_MAX_MESSAGE_SIZE);
    ws.max_message_size(max_msg).on_upgrade(move |socket| async move {
        run_session_socket(socket, state_for_socket, client_ip, credential).await;
    })
}

async fn run_session_socket(
    mut socket: WebSocket,
    state: TeamserverState,
    client_ip: SocketAddr,
    credential: SessionCredential,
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

        let out =
            session_api_dispatch_line(&app, &cmd, &value, client_ip, credential.clone()).await;

        if socket.send(Message::Text(out.into())).await.is_err() {
            break;
        }
    }
}
