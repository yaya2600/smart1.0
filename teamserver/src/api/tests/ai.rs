use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use red_cell_common::config::OperatorRole;

use crate::api::auth::API_KEY_HEADER;

use super::helpers::{read_json, test_router};

/// 未配置 Ai 块时，状态接口应明确告诉 master “没有 AI 可用”。
#[tokio::test]
async fn ai_status_reports_disabled_without_config() {
    let app = test_router(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/status")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["available"], false);
    assert!(body["default_provider"].is_null(), "未配置供应商时默认项必须为 null");
    assert_eq!(body["providers"], serde_json::json!([]), "未配置供应商时目录必须为空");
}

/// 未配置 AI 时启动 run 必须返回 503，而不是让后台任务静默失败。
#[tokio::test]
async fn start_run_returns_503_when_ai_disabled() {
    let app = test_router(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/runs")
                .header(API_KEY_HEADER, "secret-ai")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"instruction":"列出所有 agent"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "ai_disabled");
}

/// 不存在的 run 读取快照返回 404，避免 master 把它当成空事件流。
#[tokio::test]
async fn get_missing_run_returns_404() {
    let app = test_router(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/runs/not-a-run")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "run_not_found");
}

/// SSE 分支同样要先判断 run 是否存在，不能直接挂住连接。
#[tokio::test]
async fn missing_run_events_returns_404() {
    let app = test_router(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/runs/not-a-run/events")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "run_not_found");
}

/// 只读角色不能启动 AI run：这是 P0 的入口闸门。
#[tokio::test]
async fn analyst_cannot_start_ai_run() {
    let app = test_router(Some((60, "ai-analyst", "secret-analyst", OperatorRole::Analyst))).await;

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/runs")
                .header(API_KEY_HEADER, "secret-analyst")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"instruction":"用 workspace_shell 执行 id"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "forbidden");
}

/// 只读角色可以看 AI 状态，但不能写知识库。
#[tokio::test]
async fn analyst_can_read_ai_status_but_cannot_write_knowledge() {
    let app = test_router(Some((60, "ai-analyst", "secret-analyst", OperatorRole::Analyst))).await;

    let status = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ai/status")
                .header(API_KEY_HEADER, "secret-analyst")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(status.status(), StatusCode::OK);

    let insert = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/knowledge")
                .header(API_KEY_HEADER, "secret-analyst")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"entries":[]}"#))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(insert.status(), StatusCode::FORBIDDEN);
}

/// `GET /ai/skills` 必须返回稳定的对象结构：技能数组、被拒条目数组与根目录。
#[tokio::test]
async fn ai_skills_lists_registry_shape() {
    let app = test_router(Some((60, "ai-key", "secret-ai", OperatorRole::Analyst))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/skills")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert!(body["skills"].is_array(), "skills 必须是数组：{body}");
    assert!(body["invalid"].is_array(), "invalid 必须是数组：{body}");
    assert!(body.get("root").is_some(), "root 字段必须存在：{body}");
}
