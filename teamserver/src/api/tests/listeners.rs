use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use red_cell_common::ListenerConfig;

use super::helpers::*;

// ── POST /listeners ────────────────────────────────────────────────

#[tokio::test]
async fn create_listener_returns_created_summary_body() {
    let app = test_router().await;

    let response = app
        .oneshot(create_listener_request(&http_listener_json_auto("pivot")))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CREATED);
    let body = read_json(response).await;
    assert_eq!(body["name"], "pivot");
    assert_eq!(body["protocol"], "http");
    assert_eq!(body["state"]["status"], "Created");
    assert_eq!(body["config"]["protocol"], "http");
    assert_eq!(body["config"]["config"]["name"], "pivot");
    assert!(body["config"]["config"]["port_bind"].is_number());
}

#[tokio::test]
async fn create_http_listener_preserves_doh_fields_on_get() {
    let port = free_tcp_port();
    let app = test_router().await;

    let response = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_with_doh("doh-http", port)))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::CREATED);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/listeners/doh-http")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    let config: ListenerConfig =
        serde_json::from_value(body["config"].clone()).expect("listener config");
    let ListenerConfig::Http(h) = config;
    assert_eq!(h.doh_domain.as_deref(), Some("c2.example.com"));
    assert_eq!(h.doh_provider.as_deref(), Some("cloudflare"));
}

#[tokio::test]
async fn create_listener_rejects_duplicate_name() {
    let app = test_router().await;

    let create_response = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("pivot")))
        .await
        .expect("response");
    assert_eq!(create_response.status(), StatusCode::CREATED);

    let duplicate_response = app
        .oneshot(create_listener_request(&http_listener_json_auto("pivot")))
        .await
        .expect("response");

    assert_eq!(duplicate_response.status(), StatusCode::CONFLICT);
    let body = read_json(duplicate_response).await;
    assert_eq!(body["error"]["code"], "listener_already_exists");
}

#[tokio::test]
async fn create_listener_rejects_empty_name() {
    let app = test_router().await;

    let response = app
        .oneshot(create_listener_request(&http_listener_json_auto("")))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "listener_invalid_config");
}

// ── GET /listeners/{name} ───────────────────────────────────────────

#[tokio::test]
async fn get_listener_returns_summary_for_existing_listener() {
    let app = test_router().await;

    let create_response = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("pivot")))
        .await
        .expect("response");
    assert_eq!(create_response.status(), StatusCode::CREATED);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/listeners/pivot")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "pivot");
    assert_eq!(body["config"]["protocol"], "http");
    assert_eq!(body["state"]["status"], "Created");
}

#[tokio::test]
async fn get_listener_returns_not_found_for_missing_listener() {
    let app = test_router().await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/listeners/nonexistent")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "listener_not_found");
}

// ── PUT /listeners/{name} (update) ──────────────────────────────────

#[tokio::test]
async fn update_listener_replaces_config() {
    let app = test_router().await;

    // 建监听器时绑 40150，PUT 换成 40151，验证返回体反映的是新配置。
    let create_response = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("pivot", 40150)))
        .await
        .expect("response");
    assert_eq!(create_response.status(), StatusCode::CREATED);

    let update_response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/pivot")
                .header("content-type", "application/json")
                .body(Body::from(http_listener_json("pivot", 40151)))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(update_response.status(), StatusCode::OK);
    let body = read_json(update_response).await;
    assert_eq!(body["name"], "pivot");
    assert_eq!(body["config"]["config"]["port_bind"], 40151);
}

#[tokio::test]
async fn update_listener_rejects_name_mismatch() {
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("pivot")))
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/pivot")
                .header("content-type", "application/json")
                .body(Body::from(http_listener_json_auto("wrong-name")))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "listener_invalid_config");
}

#[tokio::test]
async fn update_listener_returns_not_found_for_missing() {
    let app = test_router().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/nonexistent")
                .header("content-type", "application/json")
                .body(Body::from(http_listener_json_auto("nonexistent")))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── DELETE /listeners/{name} ────────────────────────────────────────

#[tokio::test]
async fn delete_listener_removes_persisted_entry() {
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("pivot")))
        .await
        .expect("response");

    let delete_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/listeners/pivot")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(delete_response.status(), StatusCode::NO_CONTENT);

    let get_response = app
        .oneshot(
            Request::builder()
                .uri("/listeners/pivot")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(get_response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_listener_returns_not_found_for_missing() {
    let app = test_router().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/listeners/ghost")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── PUT /listeners/{name}/start ─────────────────────────────────────

#[tokio::test]
async fn start_listener_transitions_to_running() {
    let port = free_tcp_port();
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("edge", port)))
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/edge/start")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "edge");
    assert_eq!(body["state"]["status"], "Running");
}

#[tokio::test]
async fn start_listener_returns_not_found_for_missing() {
    let app = test_router().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/ghost/start")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn start_listener_rejects_already_running() {
    let port = free_tcp_port();
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("edge-dup", port)))
        .await
        .expect("response");

    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/edge-dup/start")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/edge-dup/start")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "listener_already_running");
}

// ── PUT /listeners/{name}/stop ──────────────────────────────────────

#[tokio::test]
async fn stop_listener_transitions_to_stopped() {
    let port = free_tcp_port();
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("edge-stop", port)))
        .await
        .expect("response");

    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/edge-stop/start")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/edge-stop/stop")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "edge-stop");
    assert_eq!(body["state"]["status"], "Stopped");
}

#[tokio::test]
async fn stop_listener_returns_not_found_for_missing() {
    let app = test_router().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/ghost/stop")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stop_listener_rejects_not_running() {
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("idle")))
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/idle/stop")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "listener_not_running");
}

// ── POST /listeners/{name}/mark ─────────────────────────────────────

#[tokio::test]
async fn mark_listener_start_transitions_to_running() {
    let port = free_tcp_port();
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("mark-edge", port)))
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/listeners/mark-edge/mark")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"mark":"start"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "mark-edge");
    assert_eq!(body["state"]["status"], "Running");
}

#[tokio::test]
async fn mark_listener_stop_transitions_to_stopped() {
    let port = free_tcp_port();
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("mark-stop", port)))
        .await
        .expect("response");

    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/mark-stop/start")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/listeners/mark-stop/mark")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"mark":"stop"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "mark-stop");
    assert_eq!(body["state"]["status"], "Stopped");
}

#[tokio::test]
async fn mark_listener_online_alias_transitions_to_running() {
    let port = free_tcp_port();
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("mark-online", port)))
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/listeners/mark-online/mark")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"mark":"online"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["state"]["status"], "Running");
}

#[tokio::test]
async fn mark_listener_rejects_unsupported_mark() {
    let app = test_router().await;

    let _ = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("mark-bad")))
        .await
        .expect("response");

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/listeners/mark-bad/mark")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"mark":"explode"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "listener_unsupported_mark");
}

#[tokio::test]
async fn mark_listener_returns_not_found_for_missing() {
    let app = test_router().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/listeners/ghost/mark")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"mark":"start"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── GET /listeners (list) ─────────────────────────────────────────

#[tokio::test]
async fn list_listeners_returns_empty_array_initially() {
    let app = test_router().await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/listeners")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body, serde_json::json!([]));
}

#[tokio::test]
async fn list_listeners_returns_created_listeners() {
    let app = test_router().await;

    let create_response = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("pivot-a")))
        .await
        .expect("response");
    assert_eq!(create_response.status(), StatusCode::CREATED);

    let create_response = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json_auto("pivot-b")))
        .await
        .expect("response");
    assert_eq!(create_response.status(), StatusCode::CREATED);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/listeners")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    let items = body.as_array().expect("array of listeners");
    assert_eq!(items.len(), 2);
    let names: Vec<&str> = items.iter().filter_map(|v| v["name"].as_str()).collect();
    assert!(names.contains(&"pivot-a"));
    assert!(names.contains(&"pivot-b"));
}

// ── Listener round-trip integration test ──────────────────────────

#[tokio::test]
async fn listener_rest_api_round_trip_create_get_list_update_start_stop_delete() {
    let port = free_tcp_port();
    let app = test_router().await;

    // 1. Create
    let response = app
        .clone()
        .oneshot(create_listener_request(&http_listener_json("roundtrip", port)))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = read_json(response).await;
    assert_eq!(body["name"], "roundtrip");
    assert_eq!(body["state"]["status"], "Created");

    // 2. Get
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/listeners/roundtrip")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "roundtrip");

    // 3. List
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/listeners")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    let items = body.as_array().expect("listener array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "roundtrip");

    // 4. Update (change port_bind to a new ephemeral port)
    let new_port = free_tcp_port();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/roundtrip")
                .header("content-type", "application/json")
                .body(Body::from(http_listener_json("roundtrip", new_port)))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["name"], "roundtrip");

    // 5. Start
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/roundtrip/start")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["state"]["status"], "Running");

    // 6. Stop
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/listeners/roundtrip/stop")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["state"]["status"], "Stopped");

    // 7. Delete
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/listeners/roundtrip")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Verify deletion
    let response = app
        .oneshot(
            Request::builder()
                .uri("/listeners/roundtrip")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── RBAC: analyst cannot delete listeners ─────────────────────────

// ── Audit: start/stop record audit entries ────────────────────────

// ── Analyst can GET a single listener ─────────────────────────────
