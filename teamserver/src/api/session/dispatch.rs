//! Top-level session dispatch: routes NDJSON commands to internal REST requests.
//!
//! 单机单用户模式下不再有 API key / session token：会话请求直接在进程内
//! 走一遍 `/api/v1` 路由，凭据由固定本地管理员提取器补齐。

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request as HttpRequest;
use serde_json::Value;
use tower::ServiceExt as _;

use super::builders::{build_session_rest_request, session_build_error_envelope};
use super::exec_wait::session_exec_wait;
use super::session_ws_envelope_response;

/// 把一条进程内请求送进 Axum 路由，返回原始响应。
pub(super) async fn dispatch_one(
    app: &Router,
    req: HttpRequest<Body>,
    cmd: &str,
    client_ip: SocketAddr,
) -> Result<axum::response::Response, String> {
    let mut req = req;

    // 只补来源 IP，供审计字段使用；鉴权头已随多用户体系一并删除。
    req.extensions_mut().insert(ConnectInfo(client_ip));

    app.clone().oneshot(req).await.map_err(|_| {
        serde_json::json!({
            "ok": false,
            "cmd": cmd,
            "error": "DISPATCH_FAILED",
            "message": "failed to dispatch session request"
        })
        .to_string()
    })
}

/// Dispatch one session NDJSON command through the same REST [`super::super::api_routes`] router.
pub(crate) async fn session_api_dispatch_line(
    app: &Router,
    cmd: &str,
    value: &Value,
    client_ip: SocketAddr,
) -> String {
    // Intercept agent.exec with wait=true to poll for output.
    if cmd == "agent.exec" && value.get("wait").and_then(|v| v.as_bool()) == Some(true) {
        return session_exec_wait(app, value, client_ip).await;
    }

    let inner = match build_session_rest_request(cmd, value) {
        Ok(r) => r,
        Err(e) => return session_build_error_envelope(cmd, &e),
    };

    let response = match dispatch_one(app, inner, cmd, client_ip).await {
        Ok(r) => r,
        Err(envelope) => return envelope,
    };
    session_ws_envelope_response(cmd, response).await
}
