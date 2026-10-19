//! Top-level session dispatch: routes NDJSON commands to internal REST requests.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::HeaderValue;
use axum::http::Request as HttpRequest;
use serde_json::Value;
use tower::ServiceExt as _;

use super::builders::{build_session_rest_request, session_build_error_envelope};
use super::exec_wait::session_exec_wait;
use super::session_ws_envelope_response;
use crate::api::auth::API_KEY_HEADER;
use crate::rbac::SESSION_TOKEN_HEADER;

/// Build and dispatch a single internal REST request through the Axum router,
/// returning the raw [`axum::response::Response`].
pub(super) async fn dispatch_one(
    app: &Router,
    req: HttpRequest<Body>,
    cmd: &str,
    credential: SessionCredential,
    client_ip: SocketAddr,
) -> Result<axum::response::Response, String> {
    let mut req = req;

    // 静态 API key 写入 x-api-key；session token 写入 x-session-token，
    // 两者不能同时出现，否则 REST 中间件会按前者鉴权。
    let (header_name, header_value, error_code) = match credential {
        SessionCredential::ApiKey(key) => (API_KEY_HEADER, key, "INVALID_API_KEY_HEADER"),
        SessionCredential::Session(token) => {
            (SESSION_TOKEN_HEADER, token, "INVALID_SESSION_TOKEN_HEADER")
        }
    };

    match HeaderValue::from_str(&header_value) {
        Ok(hv) => {
            req.headers_mut().insert(header_name, hv);
        }
        Err(_) => {
            return Err(serde_json::json!({
                "ok": false,
                "cmd": cmd,
                "error": error_code,
                "message": format!("{} header value is not valid HTTP", header_name)
            })
            .to_string());
        }
    }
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
    credential: SessionCredential,
) -> String {
    // Intercept agent.exec with wait=true to poll for output.
    if cmd == "agent.exec" && value.get("wait").and_then(|v| v.as_bool()) == Some(true) {
        return session_exec_wait(app, value, client_ip, credential).await;
    }

    let inner = match build_session_rest_request(cmd, value) {
        Ok(r) => r,
        Err(e) => return session_build_error_envelope(cmd, &e),
    };

    let response = match dispatch_one(app, inner, cmd, credential, client_ip).await {
        Ok(r) => r,
        Err(envelope) => return envelope,
    };
    session_ws_envelope_response(cmd, response).await
}

/// Credential presented by a session WebSocket client.
///
/// The session socket runs on the operator port behind the same REST auth
/// middleware, so it must present either a static API key (CLI clients) or an
/// operator session token (master UI after `POST /auth/login`). Keeping the two
/// cases in one enum lets [`dispatch_one`] select the correct header without
/// the caller having to know REST header names.
#[derive(Debug, Clone)]
pub(crate) enum SessionCredential {
    /// Static API key from the profile, sent as `x-api-key`.
    ApiKey(String),
    /// Operator session token, sent as `x-session-token`.
    Session(String),
}
