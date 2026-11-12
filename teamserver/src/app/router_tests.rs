//! Integration tests for `build_router` and operator-port fallback behavior.

use super::*;
use axum::body::to_bytes;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

#[tokio::test]
async fn operator_port_fallback_returns_empty_not_found() {
    let state = build_test_state().await;

    let response = build_router(state)
        .oneshot(
            Request::builder().uri("/missing").body(Body::empty()).expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    let body = to_bytes(response.into_body(), usize::MAX).await.expect("body should read");
    assert!(body.is_empty());
}

/// POST, PUT, DELETE, and HEAD requests to unknown paths must also reach
/// the `any()` fallback and return 404 NOT_FOUND with an empty body — not
/// 405 Method Not Allowed.  A regression replacing `any()` with `get()`
/// would break agent POST requests.
#[tokio::test]
async fn fallback_handles_all_methods_not_just_get() {
    use axum::http::Method;

    let state = build_test_state().await;
    let router = build_router(state);

    for method in [Method::POST, Method::PUT, Method::DELETE, Method::HEAD] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(&method)
                    .uri("/missing")
                    .body(Body::empty())
                    .expect("request should build"),
            )
            .await
            .expect("router should respond");

        assert_eq!(
            response.status(),
            axum::http::StatusCode::NOT_FOUND,
            "{method} /missing should return 404, not {}",
            response.status()
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.expect("body should read");
        assert!(body.is_empty(), "{method} /missing should return an empty body");
    }
}

/// GET /api/v1 (the info root, which has no auth middleware) must return 200 OK.
/// If the nest("/api/v1", …) call were misconfigured the request would fall
/// through to the 404 fallback handler instead.
#[tokio::test]
async fn api_v1_prefix_is_routed_not_404() {
    let state = build_test_state().await;

    // Axum 0.8 does not add automatic trailing-slash redirects; the route is
    // registered at "/api/v1" (no trailing slash) by api_routes.
    let response = build_router(state)
        .oneshot(
            Request::builder().uri("/api/v1").body(Body::empty()).expect("request should build"),
        )
        .await
        .expect("router should respond");

    // The /api/v1 info endpoint is outside the protected layer, so it
    // returns 200 OK without any API key.
    assert_ne!(
        response.status(),
        axum::http::StatusCode::NOT_FOUND,
        "/api/v1 must be routed by api_routes, not fall through to the 404 fallback"
    );
    assert_eq!(response.status(), axum::http::StatusCode::OK);
}

/// GET /api/v1/nonexistent must reach the JSON not-found handler installed
/// by `api_routes`, not the plain empty-body fallback installed on the root
/// router.  The body must contain `{"error": {"code": "not_found", …}}`.
#[tokio::test]
async fn api_v1_unknown_sub_path_returns_json_not_found() {
    let state = build_test_state().await;

    let response = build_router(state)
        .oneshot(
            Request::builder()
                .uri("/api/v1/nonexistent")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);

    let body = to_bytes(response.into_body(), usize::MAX).await.expect("body should read");
    assert!(!body.is_empty(), "/api/v1/nonexistent must return a JSON body, not an empty 404");

    let json: serde_json::Value = serde_json::from_slice(&body).expect("body should be valid JSON");
    assert_eq!(
        json["error"]["code"], "not_found",
        "expected JSON error code 'not_found' from api_routes fallback"
    );
}

/// GET /havoc without WebSocket upgrade headers must reach the WebSocket
/// handler and be rejected by axum's WebSocketUpgrade extractor rather than
/// falling through to the 404 fallback.
#[tokio::test]
async fn havoc_prefix_is_routed_not_404() {
    let state = build_test_state().await;

    // A plain GET with no `Upgrade: websocket` header causes the
    // WebSocketUpgrade extractor to reject the request.  The exact status
    // code depends on which extractor runs first (ConnectInfo vs
    // WebSocketUpgrade), but any non-404 response confirms that the
    // nest("/havoc", …) wiring is correct.
    let response = build_router(state)
        .oneshot(
            Request::builder().uri("/havoc").body(Body::empty()).expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_ne!(
        response.status(),
        axum::http::StatusCode::NOT_FOUND,
        "/havoc must be routed by websocket_routes, not fall through to the 404 fallback"
    );
}

/// Verify that `/havoc/` (with trailing slash) routes correctly when
/// `NormalizePathLayer` is applied as an outer tower service wrapper,
/// matching the production `main.rs` setup via `NormalizedMakeService`.
#[tokio::test]
async fn havoc_trailing_slash_routed_with_normalize_path_layer() {
    use tower::{Layer, ServiceExt as _};
    use tower_http::normalize_path::NormalizePathLayer;

    let state = build_test_state().await;
    // Apply NormalizePathLayer as an outer service wrapper (NOT via
    // Router::layer) so that the URI is rewritten before routing.
    let svc = NormalizePathLayer::trim_trailing_slash().layer(build_router(state));

    let response = svc
        .oneshot(
            Request::builder().uri("/havoc/").body(Body::empty()).expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_ne!(
        response.status(),
        axum::http::StatusCode::NOT_FOUND,
        "/havoc/ must NOT 404 when NormalizePathLayer normalizes the trailing slash"
    );
}

/// Verify that `/api/v1/` (with trailing slash) routes correctly when
/// `NormalizePathLayer` is applied, matching the production setup.
#[tokio::test]
async fn api_v1_trailing_slash_routed_with_normalize_path_layer() {
    use tower::{Layer, ServiceExt as _};
    use tower_http::normalize_path::NormalizePathLayer;

    let state = build_test_state().await;
    let svc = NormalizePathLayer::trim_trailing_slash().layer(build_router(state));

    let response = svc
        .oneshot(
            Request::builder().uri("/api/v1/").body(Body::empty()).expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_ne!(
        response.status(),
        axum::http::StatusCode::NOT_FOUND,
        "/api/v1/ must NOT 404 when NormalizePathLayer normalizes the trailing slash"
    );
    assert_eq!(response.status(), axum::http::StatusCode::OK);
}
