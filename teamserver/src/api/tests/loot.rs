use axum::body::{Body, to_bytes};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

use red_cell_common::config::OperatorRole;

use crate::api::api_routes;
use crate::api::auth::{API_KEY_HEADER, ApiRuntime};
use crate::api::loot::{CredentialQuery, LootQuery};
use crate::app::TeamserverState;
use crate::{AgentRegistry, AuthService, Database, EventBus, ListenerManager, LootRecord, OperatorConnectionManager, SocketRelayManager};

use super::helpers::*;

/// 把键值对收集为 JSON 对象，供 loot metadata 断言使用。
fn parameter_object(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect())
}

#[tokio::test]
async fn loot_endpoint_lists_filtered_records() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "credential".to_owned(),
            name: "credential-1".to_owned(),
            file_path: None,
            size_bytes: Some(12),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(b"Password: test".to_vec()),
            metadata: Some(parameter_object([
                ("operator", Value::String("neo".to_owned())),
                ("command_line", Value::String("sekurlsa::logonpasswords".to_owned())),
            ])),
            storage_path: None,
        })
        .await
        .expect("loot should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri("/loot?kind=credential&operator=neo")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["kind"], "credential");
    assert_eq!(body["items"][0]["operator"], "neo");
}

#[tokio::test]
async fn credentials_endpoint_lists_filtered_records() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    let credential_id = database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "credential".to_owned(),
            name: "credential-1".to_owned(),
            file_path: None,
            size_bytes: Some(12),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(b"Password: test".to_vec()),
            metadata: Some(parameter_object([
                ("operator", Value::String("neo".to_owned())),
                ("command_line", Value::String("sekurlsa::logonpasswords".to_owned())),
                ("pattern", Value::String("password".to_owned())),
            ])),
            storage_path: None,
        })
        .await
        .expect("loot should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/credentials?operator=neo&pattern=pass")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["id"], credential_id);
    assert_eq!(body["items"][0]["content"], "Password: test");
    assert_eq!(body["items"][0]["pattern"], "password");
}

#[tokio::test]
async fn get_credential_returns_specific_record_and_not_found_error() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    let credential_id = database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "credential".to_owned(),
            name: "credential-1".to_owned(),
            file_path: None,
            size_bytes: Some(12),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(b"Password: test".to_vec()),
            metadata: Some(parameter_object([
                ("operator", Value::String("neo".to_owned())),
                ("command_line", Value::String("sekurlsa::logonpasswords".to_owned())),
                ("pattern", Value::String("password".to_owned())),
            ])),
            storage_path: None,
        })
        .await
        .expect("loot should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/credentials/{credential_id}"))
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["id"], credential_id);
    assert_eq!(body["name"], "credential-1");
    assert_eq!(body["content"], "Password: test");
    assert_eq!(body["operator"], "neo");
    assert_eq!(body["pattern"], "password");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/credentials/999999")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "credential_not_found");
}

#[tokio::test]
async fn get_loot_returns_stored_bytes_and_not_found_error() {
    let profile = test_profile(Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)));
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    let loot_id = database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "download".to_owned(),
            name: "secret.bin".to_owned(),
            file_path: Some("C:/temp/secret.bin".to_owned()),
            size_bytes: Some(4),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(vec![1, 2, 3, 4]),
            metadata: None,
            storage_path: None,
        })
        .await
        .expect("loot should insert");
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
    let app = api_routes(api.clone()).with_state(TeamserverState {
        profile: profile.clone(),
        profile_path: "test.yaotl".to_owned(),
        database,
        auth: AuthService::from_profile(&profile).expect("auth service should initialize"),
        api,
        events,
        connections: OperatorConnectionManager::new(),
        agent_registry,
        listeners,
        payload_builder: crate::PayloadBuilderService::disabled_for_tests(),
        sockets,
                login_rate_limiter: crate::LoginRateLimiter::new(),
        shutdown: crate::ShutdownController::new(),
        started_at: std::time::Instant::now(),
        metrics: crate::metrics::standalone_metrics_handle(),
        corpus_dir: None,
        upload_sessions: crate::UploadSessionStore::new(),
        session_ws_max_message_size: None,
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/loot/{loot_id}"))
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok()),
        Some("application/octet-stream"),
    );
    assert_eq!(
        response.headers().get(CONTENT_DISPOSITION).and_then(|value| value.to_str().ok()),
        Some("attachment; filename=\"secret.bin\""),
    );
    let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("bytes");
    assert_eq!(bytes.as_ref(), [1, 2, 3, 4]);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/loot/999999")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "loot_not_found");
}

// ── Credential endpoint integration tests ─────────────────────────

#[tokio::test]
async fn credentials_pagination_returns_correct_slices() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    for i in 0..5 {
        database
            .loot()
            .create(&LootRecord {
                id: None,
                agent_id: 0xDEAD_BEEF,
                kind: "credential".to_owned(),
                name: format!("cred-{i}"),
                file_path: None,
                size_bytes: Some(8),
                captured_at: format!("2026-03-10T10:0{i}:00Z"),
                data: Some(format!("secret-{i}").into_bytes()),
                metadata: Some(parameter_object([("operator", Value::String("neo".to_owned()))])),
                storage_path: None,
            })
            .await
            .expect("loot should insert");
    }

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    // First page: offset=0, limit=2
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/credentials?limit=2&offset=0")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 5);
    assert_eq!(body["limit"], 2);
    assert_eq!(body["offset"], 0);
    assert_eq!(body["items"].as_array().expect("items array").len(), 2);

    // Second page: offset=2, limit=2
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/credentials?limit=2&offset=2")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 5);
    assert_eq!(body["limit"], 2);
    assert_eq!(body["offset"], 2);
    assert_eq!(body["items"].as_array().expect("items array").len(), 2);

    // Last page: offset=4, limit=2 — only 1 item left
    let response = router
        .oneshot(
            Request::builder()
                .uri("/credentials?limit=2&offset=4")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 5);
    assert_eq!(body["items"].as_array().expect("items array").len(), 1);
}

#[tokio::test]
async fn get_credential_with_invalid_id_returns_bad_request() {
    let (router, _, _) =
        test_router_with_registry(Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)))
            .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri("/credentials/not-a-number")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_credential_id");
}

#[tokio::test]
async fn get_credential_returns_not_found_for_non_credential_loot() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    let download_id = database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "download".to_owned(),
            name: "payload.bin".to_owned(),
            file_path: Some("C:/temp/payload.bin".to_owned()),
            size_bytes: Some(4),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(vec![0xDE, 0xAD]),
            metadata: None,
            storage_path: None,
        })
        .await
        .expect("loot should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri(format!("/credentials/{download_id}"))
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "credential_not_found");
}

#[tokio::test]
async fn credentials_default_pagination_applies_when_no_params() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "credential".to_owned(),
            name: "cred-only".to_owned(),
            file_path: None,
            size_bytes: Some(4),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(b"pass".to_vec()),
            metadata: None,
            storage_path: None,
        })
        .await
        .expect("loot should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri("/credentials")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["limit"], CredentialQuery::DEFAULT_LIMIT);
    assert_eq!(body["offset"], 0);
    assert_eq!(body["items"].as_array().expect("items array").len(), 1);
}

// ── Loot endpoint integration tests ───────────────────────────────

#[tokio::test]
async fn loot_pagination_returns_correct_slices() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    for i in 0..5 {
        database
            .loot()
            .create(&LootRecord {
                id: None,
                agent_id: 0xDEAD_BEEF,
                kind: "download".to_owned(),
                name: format!("file-{i}.bin"),
                file_path: Some(format!("C:/temp/file-{i}.bin")),
                size_bytes: Some(4),
                captured_at: format!("2026-03-10T10:0{i}:00Z"),
                data: Some(vec![i as u8; 4]),
                metadata: None,
                storage_path: None,
            })
            .await
            .expect("loot should insert");
    }

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    // First page: offset=0, limit=3
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/loot?limit=3&offset=0")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 5);
    assert_eq!(body["limit"], 3);
    assert_eq!(body["offset"], 0);
    assert_eq!(body["items"].as_array().expect("items array").len(), 3);

    // Second page: offset=3, limit=3 — only 2 items left
    let response = router
        .oneshot(
            Request::builder()
                .uri("/loot?limit=3&offset=3")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 5);
    assert_eq!(body["limit"], 3);
    assert_eq!(body["offset"], 3);
    assert_eq!(body["items"].as_array().expect("items array").len(), 2);
}

#[tokio::test]
async fn get_loot_with_invalid_id_returns_bad_request() {
    let (router, _, _) =
        test_router_with_registry(Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)))
            .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri("/loot/not-a-number")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_loot_id");
}

#[tokio::test]
async fn get_loot_returns_conflict_when_data_is_missing() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    let loot_id = database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "screenshot".to_owned(),
            name: "screen.png".to_owned(),
            file_path: None,
            size_bytes: None,
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: None,
            metadata: None,
            storage_path: None,
        })
        .await
        .expect("loot should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri(format!("/loot/{loot_id}"))
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "loot_missing_data");
}

#[tokio::test]
async fn loot_default_pagination_applies_when_no_params() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "download".to_owned(),
            name: "single.bin".to_owned(),
            file_path: None,
            size_bytes: Some(1),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(vec![0x42]),
            metadata: None,
            storage_path: None,
        })
        .await
        .expect("loot should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri("/loot")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["limit"], LootQuery::DEFAULT_LIMIT);
    assert_eq!(body["offset"], 0);
    assert_eq!(body["items"].as_array().expect("items array").len(), 1);
    assert!(body["items"][0]["has_data"].as_bool().expect("has_data should be bool"));
}

#[tokio::test]
async fn credentials_endpoint_excludes_non_credential_loot() {
    let database = Database::connect_in_memory().await.expect("database");
    database.agents().create(&sample_agent(0xDEAD_BEEF)).await.expect("agent should insert");
    // Insert a credential
    database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "credential".to_owned(),
            name: "cred-1".to_owned(),
            file_path: None,
            size_bytes: Some(4),
            captured_at: "2026-03-10T10:00:00Z".to_owned(),
            data: Some(b"pass".to_vec()),
            metadata: None,
            storage_path: None,
        })
        .await
        .expect("credential should insert");
    // Insert a non-credential loot
    database
        .loot()
        .create(&LootRecord {
            id: None,
            agent_id: 0xDEAD_BEEF,
            kind: "download".to_owned(),
            name: "payload.bin".to_owned(),
            file_path: Some("C:/temp/payload.bin".to_owned()),
            size_bytes: Some(4),
            captured_at: "2026-03-10T10:01:00Z".to_owned(),
            data: Some(vec![0xDE, 0xAD]),
            metadata: None,
            storage_path: None,
        })
        .await
        .expect("download should insert");

    let (router, _, _) = test_router_with_database(
        database,
        Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)),
    )
    .await;

    let response = router
        .oneshot(
            Request::builder()
                .uri("/credentials")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 1, "only credential items should be counted");
    assert_eq!(body["items"].as_array().expect("items array").len(), 1);
    assert_eq!(body["items"][0]["name"], "cred-1");
}

#[tokio::test]
async fn post_credentials_ingests_from_external_tooling() {
    let (router, _, _) =
        test_router_with_registry(Some((60, "rest-admin", "secret-admin", OperatorRole::Admin)))
            .await;

    let payload = serde_json::json!({
        "name": "RED-CELL-WINDOW\\smbprobe",
        "content": "GppLiveProof!2026",
        "kind": "password",
        "host": "192.168.50.15",
        "protocol": "smb",
        "port": 445,
        "domain": "RED-CELL-WINDOW",
        "secret_kind": "password"
    });
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/credentials")
                .header(API_KEY_HEADER, "secret-admin")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::CREATED, "ingest should succeed");
    let body = read_json(response).await;
    let id = body["id"].as_i64().expect("id");
    assert_eq!(body["agent_id"], "524E5843", "synthetic import agent");
    assert_eq!(body["name"], "RED-CELL-WINDOW\\smbprobe");

    // The record must be visible through the normal credential listing and
    // carry the source context in metadata.
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/credentials?name=smbprobe")
                .header(API_KEY_HEADER, "secret-admin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["id"], id);
    assert_eq!(body["items"][0]["content"], "GppLiveProof!2026");
    assert_eq!(body["items"][0]["metadata"]["host"], "192.168.50.15");
    assert_eq!(body["items"][0]["metadata"]["protocol"], "smb");
    assert_eq!(body["items"][0]["metadata"]["tool"], "rednetexec");

    // Synthetic import agent row exists exactly once even after repeated ingests.
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/credentials")
                .header(API_KEY_HEADER, "secret-admin")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"name": "CORP\\jdoe", "content": "Passw0rd!"}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::CREATED);
    // Second ingest reuses the same import agent row (unique agent_id primary
    // key would reject a duplicate insert).

    // Empty name/content are rejected with a structured 400.
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/credentials")
                .header(API_KEY_HEADER, "secret-admin")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::json!({"name": "  ", "content": "x"}).to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn post_credentials_denies_read_only_keys() {
    let (router, _, _) = test_router_with_registry(Some((
        60,
        "rest-analyst",
        "secret-analyst",
        OperatorRole::Analyst,
    )))
    .await;

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/credentials")
                .header(API_KEY_HEADER, "secret-analyst")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"name": "CORP\\jdoe", "content": "Passw0rd!"}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "analyst keys are read-only");
}

// ── sanitize_filename：Content-Disposition 头注入面 ─────────────────────────
//
// 该函数是 loot / payload 两条下载路径共用的头安全边界，逐项覆盖攻击payload：
// CR/LF 截断头部、引号提前闭合 filename、反斜杠吞字符、超长头、点组成名。

#[test]
fn sanitize_filename_strips_crlf_that_would_split_response_headers() {
    // CRLF 是头注入的核心payload：若原样进入头部值，攻击者可借此追加
    // Set-Cookie 等任意响应头。
    let dirty = "evil.txt\r\nSet-Cookie: admin=true";
    let clean = crate::api::loot::sanitize_filename(dirty);

    assert!(!clean.contains('\r'), "CR must be removed, got {clean:?}");
    assert!(!clean.contains('\n'), "LF must be removed, got {clean:?}");
    assert!(!clean.contains(':'), "colon is not whitelisted, got {clean:?}");
}

#[test]
fn sanitize_filename_strips_quotes_that_would_close_the_filename_parameter() {
    // 引号提前闭合 filename="..." 后，攻击者可追加额外参数。
    let dirty = "bad\".txt";
    let clean = crate::api::loot::sanitize_filename(dirty);
    assert!(!clean.contains('"'), "quote must be removed, got {clean:?}");
}

#[test]
fn sanitize_filename_strips_backslashes_and_semicolons() {
    let clean = crate::api::loot::sanitize_filename("a\\b;c.txt");
    assert!(!clean.contains('\\'), "backslash must be removed, got {clean:?}");
    assert!(!clean.contains(';'), "semicolon must be removed, got {clean:?}");
}

#[test]
fn sanitize_filename_caps_length_to_bound_header_size() {
    let dirty = "a".repeat(5000);
    let clean = crate::api::loot::sanitize_filename(&dirty);
    assert!(clean.len() <= 128, "length must be capped, got {}", clean.len());
}

#[test]
fn sanitize_filename_drops_dot_only_names_to_block_directory_traversal() {
    for dirty in [".", "..", "...", " .. "] {
        let clean = crate::api::loot::sanitize_filename(dirty);
        assert!(!clean.chars().all(|c| c == '.'), "dot-only name must be dropped: {dirty:?}");
    }
}

#[test]
fn sanitize_filename_preserves_ordinary_download_names() {
    // 不能为了安全把正常文件名也打烂：扩展名与常见分隔符必须原样保留。
    for safe in ["loot.bin", "screenshot_2026-01-01.png", "payload (1).exe", "a=b&c.txt"] {
        let clean = crate::api::loot::sanitize_filename(safe);
        assert_eq!(clean, safe, "ordinary filename must round-trip untouched");
    }
}

#[test]
fn sanitize_filename_falls_back_when_stripping_leaves_nothing_usable() {
    // 两类回退：
    // 1. 空串 / 纯空白输入 —— trim 后为空，走 fallback
    // 2. 非法字符被替换成 `_` —— 结果是一个「可用但无语义」的名字。
    //    这里刻意不断言它等于 loot.bin：把 `\r\n` 换成 `_` 之后字符串非空，
    //    而 `_` 作为文件名既安全也不会破坏 Content-Disposition，
    //    因此没有必要强制改写。下面只断言它不含任何头结构字符。
    assert_eq!(crate::api::loot::sanitize_filename(""), "loot.bin");
    assert_eq!(crate::api::loot::sanitize_filename("   "), "loot.bin");

    let clean = crate::api::loot::sanitize_filename("\r\n\t\u{7}");
    assert!(!clean.is_empty(), "must never produce an empty filename");
    assert!(
        !clean.chars().any(|c| c == '"' || c == '\r' || c == '\n' || c == ';'),
        "got {clean:?}"
    );
}
