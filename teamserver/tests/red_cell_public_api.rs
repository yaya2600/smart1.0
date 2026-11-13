//! Public-surface smoke tests for the single-user SmartLink teamserver.
//!
//! 单机单用户模型下不再有操作员登录、RBAC 与 API key；本文件只验证
//! 仓库根导出的构建与路由入口仍然可用：最小状态能装配、REST 发现端点
//! 与 agent 列表可访问、`/havoc` WebSocket 一连上就推送本机操作员快照。

mod common;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use red_cell::{
    AgentRegistry, ApiRuntime, Database, EventBus, ListenerManager, OperatorConnectionManager,
    PayloadBuilderService, ShutdownController, SocketRelayManager, TeamserverState, build_router,
};
use red_cell_common::config::Profile;
use tower::ServiceExt;

/// 最小可用 profile：只有监听地址与 Demon 段，无操作员账号、无 API 段。
fn test_profile() -> Profile {
    Profile::parse(
        r#"
        Teamserver {
          Host = "127.0.0.1"
          Port = 40056
        }

        Demon {}
        "#,
    )
    .expect("test profile should parse")
}

/// 从 profile 装配一个完整的 `TeamserverState`（内存数据库，无真实输出）。
async fn build_state(profile: Profile) -> TeamserverState {
    let database =
        Database::connect_in_memory().await.expect("in-memory database should initialize");
    let agent_registry = AgentRegistry::new(database.clone());
    let events = EventBus::new(8);
    let sockets = SocketRelayManager::new(agent_registry.clone(), events.clone());
    TeamserverState {
        profile: profile.clone(),
        profile_path: "test.yaotl".to_owned(),
        database: database.clone(),
        api: ApiRuntime::from_profile(&profile).expect("rng should work in tests"),
        events: events.clone(),
        connections: OperatorConnectionManager::new(),
        agent_registry: agent_registry.clone(),
        listeners: ListenerManager::new(database, agent_registry, events, sockets.clone()),
        payload_builder: PayloadBuilderService::disabled_for_tests(),
        sockets,
        shutdown: ShutdownController::new(),
        started_at: std::time::Instant::now(),
        metrics: red_cell::metrics::standalone_metrics_handle(),
        corpus_dir: None,
        session_ws_max_message_size: None,
        upload_sessions: red_cell::UploadSessionStore::new(),
    }
}

/// 在随机端口上起一个完整 router（REST + `/havoc` WebSocket）。
async fn spawn_full_router_server(profile: Profile) -> std::net::SocketAddr {
    let state = build_state(profile).await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind should succeed");
    let addr = tcp.local_addr().expect("local_addr should succeed");
    tokio::spawn(async move {
        let app = build_router(state);
        let _ = axum::serve(tcp, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await;
    });
    addr
}

#[tokio::test]
async fn crate_root_reexports_support_minimal_teamserver_bootstrap() {
    let shutdown = ShutdownController::new();
    let state = build_state(test_profile()).await;
    // 用调用方自己的停机句柄替换，方便断言状态未变。
    let mut state = state;
    state.shutdown = shutdown.clone();

    let response = build_router(state)
        .oneshot(
            Request::builder().uri("/missing").body(Body::empty()).expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body should be readable")
            .is_empty()
    );
    assert!(!shutdown.is_shutting_down());
}

#[tokio::test]
async fn rest_api_discovery_endpoint_responds_through_build_router() {
    let state = build_state(test_profile()).await;
    let response = build_router(state)
        .oneshot(
            Request::builder().uri("/api/v1").body(Body::empty()).expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_eq!(response.status(), StatusCode::OK);
    let body =
        to_bytes(response.into_body(), usize::MAX).await.expect("response body should be readable");
    let json: serde_json::Value =
        serde_json::from_slice(&body).expect("response should be valid JSON");
    assert!(json["version"].is_string(), "expected version field, got {json}");
    assert_eq!(json["prefix"], "/api/v1");
    assert!(json["openapi_path"].is_string(), "expected openapi_path field, got {json}");
    assert!(json["documentation_path"].is_string(), "expected documentation_path, got {json}");
}

#[tokio::test]
async fn rest_api_agents_returns_ok_for_local_caller() {
    let state = build_state(test_profile()).await;
    let response = build_router(state)
        .oneshot(
            Request::builder()
                .uri("/api/v1/agents")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("router should respond");

    assert_eq!(response.status(), StatusCode::OK);
    let body =
        to_bytes(response.into_body(), usize::MAX).await.expect("response body should be readable");
    let json: serde_json::Value =
        serde_json::from_slice(&body).expect("response should be valid JSON");
    assert!(json.is_array(), "expected JSON array of agents, got {json}");
}

#[tokio::test]
async fn websocket_snapshot_reports_local_operator_via_build_router() {
    let addr = spawn_full_router_server(test_profile()).await;
    let (raw_socket, response) = tokio_tungstenite::connect_async(format!("ws://{addr}/havoc"))
        .await
        .expect("WebSocket handshake should succeed");
    let mut socket = common::WsSession::new(raw_socket);

    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);

    // 单机单用户：连接建立后无需登录，首帧即操作员快照。
    let operators = common::read_operator_snapshot(&mut socket)
        .await
        .expect("should receive operator snapshot");
    assert_eq!(operators.len(), 1, "single-user server should expose exactly one operator");
    assert_eq!(operators[0].username, "local");
}
