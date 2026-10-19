//! REST authentication via operator session tokens issued by `POST /auth/login`.
//!
//! The master UI logs in once and then reuses the returned token on every REST
//! call, so the `/api/v1` middleware must accept a session token exactly like a
//! static API key. These tests pin that behaviour: token in the `Authorization`
//! header, token in `x-session-token`, role inheritance, expiry enforcement, and
//! the rule that a request which explicitly presents a bad `x-api-key` is never
//! silently upgraded through the session-token fallback.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use red_cell_common::config::OperatorRole;
use red_cell_common::crypto::hash_password_sha3;

use super::helpers::*;
use crate::api::auth::AuthMethod;
use crate::api::session::SessionCredential;

/// Log in through the real REST endpoint and return the issued session token.
async fn login_token(app: &axum::Router, user: &str, password: &str) -> String {
    let hash = hash_password_sha3(password);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(format!(r#"{{"user":"{user}","password_sha3":"{hash}"}}"#)))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK, "login for {user} must succeed");
    let body = read_json(response).await;
    body["token"].as_str().expect("token must be a string").to_owned()
}

/// GET a protected endpoint with the token in the `Authorization` header.
async fn get_with_bearer(app: &axum::Router, token: &str, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response")
}

/// GET a protected endpoint with the token in the `x-session-token` header.
async fn get_with_session_header(
    app: &axum::Router,
    token: &str,
    uri: &str,
) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("x-session-token", token)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response")
}

#[tokio::test]
async fn session_token_authenticates_rest_request_via_bearer_header() {
    let (app, _, _) =
        test_router_with_registry(Some((60, "k", "test-key", OperatorRole::Admin))).await;

    let token = login_token(&app, "Neo", "password1234").await;
    let response = get_with_bearer(&app, &token, "/agents").await;

    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a session token must be accepted wherever an API key is"
    );
}

#[tokio::test]
async fn session_token_authenticates_rest_request_via_dedicated_header() {
    let (app, _, _) =
        test_router_with_registry(Some((60, "k", "test-key", OperatorRole::Admin))).await;

    let token = login_token(&app, "Neo", "password1234").await;
    let response = get_with_session_header(&app, &token, "/agents").await;

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn whoami_reports_session_token_auth_method() {
    let (app, _, _) =
        test_router_with_registry(Some((60, "k", "test-key", OperatorRole::Admin))).await;

    let token = login_token(&app, "Neo", "password1234").await;
    let response = get_with_bearer(&app, &token, "/operators/whoami").await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "Neo");
    assert_eq!(
        body["auth_method"], "session_token",
        "whoami must distinguish a session token from a static API key"
    );
    let _ = AuthMethod::SessionToken;
}

#[tokio::test]
async fn analyst_session_token_is_allowed_to_read_but_not_to_task_agents() {
    // `test_profile` creates `Neo` without a role, which inherits the profile
    // default (Operator). Create a dedicated Analyst account through the REST
    // surface so the session token carries the Analyst role.
    let (app, _, _) =
        test_router_with_registry(Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)))
            .await;

    let admin_token = login_token(&app, "Neo", "password1234").await;
    let create = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/operators")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"username":"smith","password":"analyst-pass","role":"Analyst"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(create.status(), StatusCode::CREATED, "admin must create the analyst operator");

    let analyst_token = login_token(&app, "smith", "analyst-pass").await;

    let read = get_with_bearer(&app, &analyst_token, "/agents").await;
    assert_eq!(read.status(), StatusCode::OK, "Analyst may read the agent list");

    let task = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/agents/DEAD0001/task")
                .header("authorization", format!("Bearer {analyst_token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"command":"whoami"}"#))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(task.status(), StatusCode::FORBIDDEN, "Analyst must not be able to task agents");
}

#[tokio::test]
async fn expired_session_token_is_rejected() {
    // A zero TTL makes `expiry_at` report `TtlExceeded` on every check, which is
    // what the middleware explicitly validates before trusting the token.
    let (app, _, _) = test_router_with_session_policy(
        Some((60, "k", "test-key", OperatorRole::Admin)),
        crate::SessionPolicy { ttl: Some(Duration::ZERO), idle_timeout: None },
    )
    .await;

    let token = login_token(&app, "Neo", "password1234").await;
    let response = get_with_bearer(&app, &token, "/agents").await;

    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "an expired session token must not authenticate"
    );
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_api_key");
}

#[tokio::test]
async fn request_without_any_credential_is_rejected() {
    let (app, _, _) =
        test_router_with_registry(Some((60, "k", "test-key", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder().method("GET").uri("/agents").body(Body::empty()).expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "missing_api_key");
}

#[tokio::test]
async fn valid_api_key_takes_precedence_over_session_token() {
    let (app, _, _) =
        test_router_with_registry(Some((60, "k", "test-key", OperatorRole::Admin))).await;

    let token = login_token(&app, "Neo", "password1234").await;
    // Both credentials present: the static key must win, so `whoami` reports
    // `api_key` and not `session_token`.
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/operators/whoami")
                .header("Authorization", format!("Bearer {token}"))
                .header("x-api-key", "test-key")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["auth_method"], "api_key");
    assert_eq!(body["name"], "k", "identity must come from the API key, not the session");
}

#[tokio::test]
async fn invalid_api_key_is_not_upgraded_by_a_valid_session_token() {
    let (app, _, _) =
        test_router_with_registry(Some((60, "k", "test-key", OperatorRole::Admin))).await;

    let token = login_token(&app, "Neo", "password1234").await;
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/agents")
                .header("x-api-key", "definitely-not-a-real-key")
                .header("x-session-token", &token)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "an explicitly presented bad API key must fail, never fall through to the session token"
    );
}

#[tokio::test]
async fn session_token_authenticates_session_websocket_dispatch() {
    let (app, _, _) =
        test_router_with_registry(Some((60, "k", "test-key", OperatorRole::Admin))).await;

    let token = login_token(&app, "Neo", "password1234").await;
    let value = serde_json::json!({"cmd": "status"});
    let line = crate::api::session::session_api_dispatch_line(
        &app,
        "status",
        &value,
        std::net::SocketAddr::from(([127, 0, 0, 1], 12345)),
        SessionCredential::Session(token),
    )
    .await;

    let parsed: serde_json::Value = serde_json::from_str(&line).expect("session line json");
    assert_eq!(
        parsed["ok"], true,
        "session token must work on the session dispatch path: {parsed}"
    );
    assert_eq!(parsed["cmd"], "status");
}
