//! `/ai/memory` 接口测试：作用域解析、增删查导出、角色闸门。

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use red_cell_common::config::OperatorRole;

use crate::api::auth::API_KEY_HEADER;

use super::helpers::{read_json, test_router_with_ai_database};

/// 绑定数据库后，空记忆库应返回 200 与空数组，而不是 503。
#[tokio::test]
async fn list_memory_returns_empty_entries() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/memory")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["entries"], serde_json::json!([]), "空库必须返回空数组");
}

/// 写入 → 列表 → 导出 → 删除：整条链路都应落在 engagement 缺省作用域里。
///
/// 导出这一步顺带证明静态路由 `/ai/memory/export` 不会被 `/{id}` 吞掉——
/// 一旦被当成 id 解析，`Path<i64>` 会直接 400。
#[tokio::test]
async fn memory_write_list_export_delete_round_trip() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let created = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/memory")
                .header(API_KEY_HEADER, "secret-ai")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"scope":"engagement","title":"内网线索","content":"A1 常驻 10.0.0.10"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(created.status(), StatusCode::OK);
    let created = read_json(created).await;
    let id = created["id"].as_i64().expect("写入必须返回数字 id");
    assert_eq!(created["scope"], "engagement");
    assert_eq!(created["scope_key"], "default", "engagement 缺省键必须是 default");
    assert_eq!(created["title"], "内网线索");

    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ai/memory?scope=engagement")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = read_json(listed).await;
    let entries = listed["entries"].as_array().expect("entries 必须是数组");
    assert_eq!(entries.len(), 1, "同作用域只应看到刚写入的一条");
    assert_eq!(entries[0]["id"], id);

    let exported = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ai/memory/export?scope=engagement")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(exported.status(), StatusCode::OK);
    let exported = read_json(exported).await;
    assert_eq!(
        exported["version"],
        serde_json::json!(crate::ai::memory::MEMORY_EXPORT_VERSION),
        "导出格式版本必须跟随代码常量，禁止写死"
    );
    assert_eq!(exported["scope"], "engagement");
    assert_eq!(exported["entries"].as_array().map(Vec::len), Some(1));

    let deleted = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/ai/memory/{id}?scope=engagement"))
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(deleted.status(), StatusCode::OK);
    let deleted = read_json(deleted).await;
    assert_eq!(deleted["deleted"], true);
}

/// 未知作用域必须 400 `invalid_scope`，不能悄悄退化成 engagement。
#[tokio::test]
async fn unknown_scope_is_rejected() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/memory?scope=bogus")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_scope");
}

/// run / agent 作用域缺 scope_key 时必须 400，避免串到别的 run 或 agent。
#[tokio::test]
async fn run_scope_without_key_is_rejected() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/memory?scope=run")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = read_json(response).await;
    assert_eq!(body["error"]["code"], "missing_scope_key");
}

/// 只读角色能查记忆，但不能写。
#[tokio::test]
async fn analyst_can_read_memory_but_cannot_write() {
    let (app, _database) = test_router_with_ai_database(Some((
        60,
        "ai-analyst",
        "secret-analyst",
        OperatorRole::Analyst,
    )))
    .await;

    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ai/memory?scope=engagement")
                .header(API_KEY_HEADER, "secret-analyst")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(listed.status(), StatusCode::OK);

    let created = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/memory")
                .header(API_KEY_HEADER, "secret-analyst")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"scope":"engagement","title":"越权","content":"不该写进去"}"#))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(created.status(), StatusCode::FORBIDDEN);
}

/// `global` 是 v2 新增作用域：缺省键固定为 `default`，与 `engagement` 互不串数据。
#[tokio::test]
async fn global_scope_is_isolated_from_engagement() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let created = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/memory")
                .header(API_KEY_HEADER, "secret-ai")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"scope":"global","title":"通用偏好","content":"输出一律用中文"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(created.status(), StatusCode::OK);
    let created = read_json(created).await;
    assert_eq!(created["scope"], "global");
    assert_eq!(created["scope_key"], "default", "global 缺省键固定 default");

    let global_list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ai/memory?scope=global")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(global_list.status(), StatusCode::OK);
    let global_list = read_json(global_list).await;
    assert_eq!(
        global_list["entries"].as_array().map(Vec::len),
        Some(1),
        "global 作用域应只看到刚写入的一条"
    );

    let engagement_list = app
        .oneshot(
            Request::builder()
                .uri("/ai/memory?scope=engagement")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    let engagement_list = read_json(engagement_list).await;
    assert_eq!(
        engagement_list["entries"].as_array().map(Vec::len),
        Some(0),
        "engagement 不得看到 global 条目"
    );
}

/// 文档里的 `session` / `project` 别名必须在 API 层落到 `run` / `engagement`。
#[tokio::test]
async fn scope_aliases_resolve_to_canonical_names() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let project = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/memory")
                .header(API_KEY_HEADER, "secret-ai")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"scope":"project","title":"别名","content":"project 应归一为 engagement"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(project.status(), StatusCode::OK);
    assert_eq!(read_json(project).await["scope"], "engagement");

    // session 归一为 run，但 run 必须显式带 scope_key，否则 400。
    let session = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ai/memory")
                .header(API_KEY_HEADER, "secret-ai")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"scope":"session","title":"别名","content":"session 缺键应被拒"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(session.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(session).await["error"]["code"], "missing_scope_key");
}

/// 同标题新值覆盖旧值：列表只给新值，历史链接口能把旧版本翻出来。
///
/// 顺带证明静态路由 `/ai/memory/history` 不会被 `/ai/memory/{id}` 吞掉。
#[tokio::test]
async fn memory_history_exposes_superseded_versions() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let mut ids = Vec::new();
    for content in ["A1 常驻 10.0.0.10", "A1 迁移到 10.0.0.20"] {
        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/memory")
                    .header(API_KEY_HEADER, "secret-ai")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"scope":"engagement","title":"dc-notes","content":"{content}"}}"#
                    )))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(created.status(), StatusCode::OK);
        ids.push(read_json(created).await["id"].as_i64().expect("id"));
    }
    assert_ne!(ids[0], ids[1], "内容变化必须产生新版本，而不是原地改");

    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ai/memory?scope=engagement")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    let listed = read_json(listed).await;
    let entries = listed["entries"].as_array().expect("entries 必须是数组");
    assert_eq!(entries.len(), 1, "默认只返回当前有效值");
    assert_eq!(entries[0]["id"], ids[1]);
    assert_eq!(entries[0]["content"], "A1 迁移到 10.0.0.20");

    let history = app
        .oneshot(
            Request::builder()
                .uri("/ai/memory/history?scope=engagement&title=dc-notes")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(history.status(), StatusCode::OK);
    let history = read_json(history).await;
    assert_eq!(history["title"], "dc-notes");
    let chain = history["entries"].as_array().expect("entries 必须是数组");
    assert_eq!(chain.len(), 2, "历史链必须包含旧版本");
    assert_eq!(chain[0]["id"], ids[1], "最新版本排在最前");
    assert_eq!(chain[0]["superseded_by"], serde_json::Value::Null);
    assert_eq!(chain[1]["id"], ids[0]);
    assert_eq!(chain[1]["superseded_by"], ids[1], "旧版本必须指向新版本");
    assert_eq!(chain[1]["content"], "A1 常驻 10.0.0.10");
}

/// 历史链接口缺少 title 时要给 400，而不是回退成整表导出。
#[tokio::test]
async fn memory_history_requires_title() {
    let (app, _database) =
        test_router_with_ai_database(Some((60, "ai-key", "secret-ai", OperatorRole::Admin))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/ai/memory/history?scope=engagement")
                .header(API_KEY_HEADER, "secret-ai")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
