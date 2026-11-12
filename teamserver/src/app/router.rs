//! Production Axum router construction and operator-port fallback handling.

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::IntoResponse,
    routing::{any, get},
};

use crate::api_routes;

use super::state::TeamserverState;

/// Build the main teamserver router used by the binary and integration tests.
pub fn build_router(state: TeamserverState) -> Router {
    // 单机单用户：REST 运行时不再需要会话注册表，直接复用已构造的 ApiRuntime。
    let api = state.api.clone();

    let router = Router::new()
        .route("/havoc", get(crate::websocket_handler::<TeamserverState>))
        // 屏幕流端点不走 `/api/v1` 的 x-api-key 中间件：浏览器原生 WebSocket
        // 无法设置自定义请求头，鉴权改由连接后的首帧 JSON 完成。
        .route("/ws/screen/{agent_id}", get(crate::websocket::screen_ws_handler))
        .nest("/api/v1", api_routes(api.clone()));

    router.fallback(any(teamserver_fallback)).with_state(state)
}

async fn teamserver_fallback(
    State(_state): State<TeamserverState>,
    request: Request<Body>,
) -> impl IntoResponse {
    tracing::debug!(
        method = %request.method(),
        path = %request.uri().path(),
        "teamserver operator port fallback hit"
    );
    StatusCode::NOT_FOUND.into_response()
}
