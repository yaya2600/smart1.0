//! REST API 测试基座。
//!
//! 单机单用户模式没有 API key、速率限制与操作员表：路由直接接受本机请求，
//! 身份固定为本地管理员，因此这里只负责搭出一个可用的内存态 teamserver。

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::response::Response;
use serde_json::Value;
use zeroize::Zeroizing;

use red_cell_common::AgentRecord;
use red_cell_common::config::Profile;

use crate::api::api_routes;
use crate::api::auth::ApiRuntime;
use crate::app::TeamserverState;
use crate::{
    AgentRegistry, Database, EventBus, ListenerManager, OperatorConnectionManager,
    SocketRelayManager,
};

/// 构造一个只处理 API 请求的路由（不关心代理注册表）。
pub(super) async fn test_router() -> Router {
    test_router_with_registry().await.0
}

/// 构造绑定指定数据库的路由，并返回共享的代理注册表。
pub(super) async fn test_router_from_database(database: Database) -> (Router, AgentRegistry) {
    let profile = test_profile();
    let agent_registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(agent_registry.clone(), events.clone());
    let listeners = ListenerManager::new(
        database.clone(),
        agent_registry.clone(),
        events.clone(),
        sockets.clone(),
    )
    .with_demon_allow_legacy_ctr(true);

    let api = ApiRuntime::from_profile(&profile).expect("rng should work in tests");

    (
        api_routes(api.clone()).with_state(TeamserverState {
            profile,
            profile_path: "test.yaotl".to_owned(),
            database,
            api,
            events,
            connections: OperatorConnectionManager::new(),
            agent_registry: agent_registry.clone(),
            listeners,
            payload_builder: crate::PayloadBuilderService::disabled_for_tests(),
            sockets,
            shutdown: crate::ShutdownController::new(),
            started_at: std::time::Instant::now(),
            metrics: crate::metrics::standalone_metrics_handle(),
            corpus_dir: None,
            upload_sessions: crate::UploadSessionStore::new(),
            session_ws_max_message_size: None,
        }),
        agent_registry,
    )
}

/// 构造一个内存数据库路由，并返回共享的代理注册表。
pub(super) async fn test_router_with_registry() -> (Router, AgentRegistry) {
    let database = Database::connect_in_memory().await.expect("database");
    test_router_from_database(database).await
}

/// 用指定 profile 搭路由；调用方自行准备数据库。
///
/// 目前测试面统一走 `test_router_from_database`，这里保留给需要自定义 profile 的用例。
#[allow(dead_code)]
pub(super) async fn build_router_from_profile(profile: Profile, database: Database) -> Router {
    let agent_registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(agent_registry.clone(), events.clone());
    let listeners = ListenerManager::new(
        database.clone(),
        agent_registry.clone(),
        events.clone(),
        sockets.clone(),
    )
    .with_demon_allow_legacy_ctr(true);

    let api = ApiRuntime::from_profile(&profile).expect("rng should work in tests");

    api_routes(api.clone()).with_state(TeamserverState {
        profile,
        profile_path: "test.yaotl".to_owned(),
        database,
        api,
        events,
        connections: OperatorConnectionManager::new(),
        agent_registry,
        listeners,
        payload_builder: crate::PayloadBuilderService::disabled_for_tests(),
        sockets,
        shutdown: crate::ShutdownController::new(),
        started_at: std::time::Instant::now(),
        metrics: crate::metrics::standalone_metrics_handle(),
        corpus_dir: None,
        upload_sessions: crate::UploadSessionStore::new(),
        session_ws_max_message_size: None,
    })
}

/// 最小可解析 profile：只有监听地址与 Demon 段。
pub(super) fn test_profile() -> Profile {
    Profile::parse(
        r#"
            Teamserver {
              Host = "127.0.0.1"
              Port = 40056
            }

            Demon {}
            "#,
    )
    .expect("profile")
}

/// 读取响应体并按 JSON 解析。
pub(super) async fn read_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("response body bytes");
    serde_json::from_slice(&bytes).expect("json body")
}

/// 构造一条可注册进代理表的样例记录。
pub(super) fn sample_agent(agent_id: u32) -> AgentRecord {
    AgentRecord {
        agent_id,
        active: true,
        reason: "http".to_owned(),
        note: String::new(),
        encryption: red_cell_common::AgentEncryptionInfo {
            aes_key: Zeroizing::new(vec![0x11; 32]),
            aes_iv: Zeroizing::new(vec![0x22; 16]),
            monotonic_ctr: false,
        },
        hostname: "wkstn-01".to_owned(),
        username: "operator".to_owned(),
        domain_name: "REDCELL".to_owned(),
        external_ip: "203.0.113.10".to_owned(),
        internal_ip: "10.0.0.10".to_owned(),
        process_name: "demon.exe".to_owned(),
        process_path: "C:\\Windows\\System32\\demon.exe".to_owned(),
        base_address: 0x140000000,
        process_pid: 4444,
        process_tid: 4445,
        process_ppid: 1000,
        process_arch: "x64".to_owned(),
        elevated: true,
        os_version: "Windows 11".to_owned(),
        os_build: 0,
        os_arch: "x64".to_owned(),
        sleep_delay: 5,
        sleep_jitter: 10,
        kill_date: None,
        working_hours: None,
        first_call_in: "2026-03-09T20:00:00Z".to_owned(),
        last_call_in: "2026-03-09T20:05:00Z".to_owned(),
        archon_magic: None,
    }
}

/// 以临时端口构造一个 HTTP 监听器 JSON：名字取入参，绑定地址固定回环。
pub(super) fn http_listener_json_auto(name: &str) -> String {
    http_listener_json(name, free_tcp_port())
}

pub(super) fn http_listener_json(name: &str, port: u16) -> String {
    format!(
        r#"{{"protocol":"http","config":{{"name":"{name}","hosts":["127.0.0.1"],"host_bind":"127.0.0.1","host_rotation":"round-robin","port_bind":{port},"uris":["/"],"secure":false}}}}"#
    )
}

pub(super) fn http_listener_json_with_doh(name: &str, port: u16) -> String {
    format!(
        r#"{{"protocol":"http","config":{{"name":"{name}","hosts":["127.0.0.1"],"host_bind":"127.0.0.1","host_rotation":"round-robin","port_bind":{port},"uris":["/"],"secure":false,"doh_domain":"c2.example.com","doh_provider":"cloudflare"}}}}"#
    )
}

pub(super) fn free_tcp_port() -> u16 {
    let sock =
        std::net::TcpListener::bind("127.0.0.1:0").expect("failed to bind ephemeral TCP socket");
    sock.local_addr().expect("failed to read local addr").port()
}

pub(super) fn create_listener_request(body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/listeners")
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .expect("request")
}

/// 构造一个绑定了内存数据库的 AI 路由，专供 `/ai/memory` 一类需要落库的测试使用。
///
/// 其它 helper 走 `ApiRuntime::from_profile`，AI 运行时拿不到记忆库，记忆接口会
/// 一律返回 503；这里改用 `from_profile_with_database`，让读写真正落到 SQLite。
pub(super) async fn test_router_with_ai_database() -> (Router, Database) {
    let database = Database::connect_in_memory().await.expect("database");
    let profile = test_profile();
    let agent_registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(agent_registry.clone(), events.clone());
    let listeners = ListenerManager::new(
        database.clone(),
        agent_registry.clone(),
        events.clone(),
        sockets.clone(),
    )
    .with_demon_allow_legacy_ctr(true);

    // 关键差异：绑定数据库后，AI 运行时才会建好 chat / knowledge / memory / run 四个库。
    let api = ApiRuntime::from_profile_with_database(&profile, Some(&database)).expect("api");

    (
        api_routes(api.clone()).with_state(TeamserverState {
            profile,
            profile_path: "test.yaotl".to_owned(),
            database: database.clone(),
            api,
            events,
            connections: OperatorConnectionManager::new(),
            agent_registry,
            listeners,
            payload_builder: crate::PayloadBuilderService::disabled_for_tests(),
            sockets,
            shutdown: crate::ShutdownController::new(),
            started_at: std::time::Instant::now(),
            metrics: crate::metrics::standalone_metrics_handle(),
            corpus_dir: None,
            upload_sessions: crate::UploadSessionStore::new(),
            session_ws_max_message_size: None,
        }),
        database,
    )
}
