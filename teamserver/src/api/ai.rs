//! 内置 AI 的 REST 控制面。
//!
//! master 用这里的接口发起自然语言任务、轮询/订阅事件、确认危险动作。
//! 所有路由都挂在 `/api/v1` 的鉴权中间件之后，并逐个挂载 RBAC 守卫：
//! 读接口用 `ReadApiAccess`，会改动 run 或知识库的接口用 `TaskAgentApiAccess`。
//! `Extension<SessionCredential>` 一定来自真实登录身份；AI 自己不会成为
//! 独立的审计主体。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;
use tracing::info;

use crate::ai::knowledge::NewKnowledge;
use crate::ai::run::{AiRunError, RunEvent, RunEventBody};
use crate::ai::session::SessionApi;
use crate::api::errors::json_error_response;
use crate::api::session::SessionCredential;
use crate::api::{ReadApiAccess, TaskAgentApiAccess, api_routes};
use crate::app::TeamserverState;

/// SSE 心跳间隔。
const SSE_KEEPALIVE_SECS: u64 = 15;
/// `POST /ai/runs` 请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct StartRunRequest {
    /// 自然语言指令。
    pub instruction: String,
    /// 可选会话 ID；相同会话会复用最近 40 条消息。
    pub session_id: Option<String>,
    /// 可选供应商 ID；不传时使用 profile 的默认供应商。
    pub provider: Option<String>,
    /// 可选模型名；必须属于所选供应商，不传时使用该供应商的默认模型。
    pub model: Option<String>,
}

/// 快照查询参数。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct SnapshotQuery {
    /// 只返回序号大于该值的事件。
    pub after: Option<u64>,
}

/// 确认请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct ConfirmRequest {
    /// 一次性确认令牌。
    pub token: String,
    /// 批准范围：`once`（默认）只批准本批次；`run` 表示本次 run 内同类动作不再询问。
    pub scope: Option<String>,
}

/// `POST /ai/runs`：启动一次后台 run。
pub(crate) async fn start_run(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Extension(credential): Extension<SessionCredential>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Result<Json<StartRunRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                rejection.body_text(),
            );
        }
    };

    // 测试或未注入 ConnectInfo 的调用方没有真实来源 IP，仅影响审计字段。
    let client_ip = connect_info
        .map_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)), |Extension(ConnectInfo(addr))| addr);
    let session = SessionApi::new(
        api_routes(state.api.clone().with_auth_service(state.auth.clone()))
            .with_state(state.clone()),
        client_ip,
        credential,
    );
    match state
        .api
        .ai_runtime()
        .start(
            body.instruction,
            access.key_id.clone(),
            access.role,
            body.session_id,
            session,
            body.provider,
            body.model,
        )
        .await
    {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `GET /ai/runs/{run_id}`：读取快照。
pub(crate) async fn get_run(
    State(state): State<TeamserverState>,
    access: ReadApiAccess,
    Path(run_id): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    match state.api.ai_runtime().snapshot(&run_id, &access.key_id, query.after).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `GET /ai/runs/{run_id}/events`：SSE 事件流。
///
/// 先订阅再取快照，避免两者之间丢事件；快照里的事件按 `seq` 去重后先回放，
/// 再转发实时事件。终态事件发送完即关闭连接。
pub(crate) async fn run_events(
    State(state): State<TeamserverState>,
    access: ReadApiAccess,
    Path(run_id): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    let ai = state.api.ai_runtime();
    let receiver = match ai.subscribe(&run_id, &access.key_id).await {
        Ok(receiver) => receiver,
        Err(error) => return ai_error_response(error),
    };
    let snapshot = match ai.snapshot(&run_id, &access.key_id, query.after).await {
        Ok(snapshot) => snapshot,
        Err(error) => return ai_error_response(error),
    };

    let state_stream = EventStream {
        receiver,
        replay: snapshot.events.into_iter().collect(),
        last_seq: query.after.unwrap_or(0),
        finished: snapshot.status.is_terminal(),
    };
    let stream = stream::unfold(state_stream, |mut state| async move {
        loop {
            if let Some(event) = state.replay.pop_front() {
                state.last_seq = event.seq;
                if matches!(event.body, RunEventBody::Done { .. }) {
                    state.finished = true;
                }
                return Some((Ok::<_, Infallible>(to_sse_event(&event)), state));
            }
            if state.finished {
                return None;
            }

            match state.receiver.recv().await {
                Ok(event) => {
                    if event.seq <= state.last_seq {
                        continue;
                    }
                    state.last_seq = event.seq;
                    if matches!(event.body, RunEventBody::Done { .. }) {
                        state.finished = true;
                    }
                    return Some((Ok::<_, Infallible>(to_sse_event(&event)), state));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(SSE_KEEPALIVE_SECS)))
        .into_response()
}

/// `POST /ai/runs/{run_id}/confirm`：确认危险动作。
pub(crate) async fn confirm_run(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Path(run_id): Path<String>,
    body: Result<Json<ConfirmRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                rejection.body_text(),
            );
        }
    };
    let approve_for_run = body.scope.as_deref() == Some("run");
    match state
        .api
        .ai_runtime()
        .confirm(&run_id, &access.key_id, &body.token, approve_for_run)
        .await
    {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `POST /ai/runs/{run_id}/cancel`：取消 run。
pub(crate) async fn cancel_run(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Path(run_id): Path<String>,
) -> Response {
    match state.api.ai_runtime().cancel(&run_id, &access.key_id).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `GET /ai/status`：给 master 判断是否显示 AI 入口。
pub(crate) async fn get_status(
    State(state): State<TeamserverState>,
    _access: ReadApiAccess,
) -> Response {
    Json(state.api.ai_runtime().status_view()).into_response()
}

/// 知识库列表查询参数。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct KnowledgeQuery {
    /// 可选关键词；为空时按更新时间倒序。
    pub query: Option<String>,
    /// 返回条数；缺省 50，服务端最多 200。
    pub limit: Option<usize>,
}

/// 批量写入请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct InsertKnowledgeRequest {
    /// 来源会话 ID；手工录入时可为空。
    pub session_id: Option<String>,
    /// 待写入条目；同标题会更新而不是新增。
    #[serde(default)]
    pub entries: Vec<NewKnowledge>,
}

/// 蒸馏请求体。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct DistillRequest {
    /// 可选供应商 ID；不传时用 profile 默认值。
    pub provider: Option<String>,
    /// 可选模型名；必须属于所选供应商。
    pub model: Option<String>,
}

/// `GET /ai/knowledge`：列表与关键词检索。
pub(crate) async fn list_knowledge(
    State(state): State<TeamserverState>,
    _access: ReadApiAccess,
    Query(query): Query<KnowledgeQuery>,
) -> Response {
    /// 未指定条数时的默认返回量。
    const DEFAULT_LIMIT: usize = 50;
    match state
        .api
        .ai_runtime()
        .knowledge_list(query.query, query.limit.unwrap_or(DEFAULT_LIMIT))
        .await
    {
        Ok(items) => Json(items).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `POST /ai/knowledge`：批量写入候选条目。
pub(crate) async fn insert_knowledge(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    body: Result<Json<InsertKnowledgeRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                rejection.body_text(),
            );
        }
    };
    match state
        .api
        .ai_runtime()
        .knowledge_insert(body.session_id, body.entries, &access.key_id)
        .await
    {
        Ok(entries) => {
            info!(operator = %access.key_id, count = entries.len(), "写入 AI 知识库");
            Json(json!({ "entries": entries })).into_response()
        }
        Err(error) => ai_error_response(error),
    }
}

/// `DELETE /ai/knowledge/{id}`：删除单条知识。
pub(crate) async fn delete_knowledge(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Path(id): Path<i64>,
) -> Response {
    match state.api.ai_runtime().knowledge_delete(id).await {
        Ok(deleted) => {
            info!(operator = %access.key_id, id, deleted, "删除 AI 知识条目");
            Json(json!({ "deleted": deleted })).into_response()
        }
        Err(error) => ai_error_response(error),
    }
}

/// `POST /ai/sessions/{session_id}/distill`：蒸馏会话，只返回候选。
pub(crate) async fn distill_session(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Path(session_id): Path<String>,
    body: Result<Json<DistillRequest>, JsonRejection>,
) -> Response {
    let request = match body {
        Ok(Json(request)) => request,
        Err(rejection) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                rejection.body_text(),
            );
        }
    };
    match state
        .api
        .ai_runtime()
        .distill(&access.key_id, &session_id, request.provider, request.model)
        .await
    {
        Ok(result) => {
            info!(
                operator = %access.key_id,
                session_id = %result.session_id,
                candidates = result.entries.len(),
                "AI 会话蒸馏返回候选"
            );
            Json(result).into_response()
        }
        Err(error) => ai_error_response(error),
    }
}

/// SSE 事件流内部状态。
struct EventStream {
    /// 实时事件订阅。
    receiver: broadcast::Receiver<RunEvent>,
    /// 快照回放队列。
    replay: VecDeque<RunEvent>,
    /// 已发送的最大序号。
    last_seq: u64,
    /// 是否已经发出终态事件。
    finished: bool,
}

/// 把 run 事件转换成 SSE 帧。
fn to_sse_event(event: &RunEvent) -> Event {
    let name = match &event.body {
        RunEventBody::Status { .. } => "status",
        RunEventBody::TextDelta { .. } => "text",
        RunEventBody::ToolCall { .. } => "tool_call",
        RunEventBody::ToolResult { .. } => "tool_result",
        RunEventBody::ConfirmRequest { .. } => "confirm_request",
        RunEventBody::Done { .. } => "done",
        RunEventBody::Error { .. } => "error",
    };
    let payload = serde_json::to_string(event).unwrap_or_else(|error| {
        serde_json::json!({
            "type": "error",
            "code": "SERIALIZE_FAILED",
            "message": error.to_string(),
        })
        .to_string()
    });
    Event::default().event(name).data(payload)
}

/// 把内部错误映射为 REST 错误。
fn ai_error_response(error: AiRunError) -> Response {
    let (status, code) = match &error {
        AiRunError::Disabled(_) => (StatusCode::SERVICE_UNAVAILABLE, "ai_disabled"),
        AiRunError::UnknownProvider(_) => (StatusCode::BAD_REQUEST, "ai_unknown_provider"),
        AiRunError::UnknownModel { .. } => (StatusCode::BAD_REQUEST, "ai_unknown_model"),
        AiRunError::NotFound => (StatusCode::NOT_FOUND, "run_not_found"),
        AiRunError::Forbidden => (StatusCode::FORBIDDEN, "run_forbidden"),
        AiRunError::InvalidState(_) => (StatusCode::CONFLICT, "invalid_run_state"),
        AiRunError::InvalidTransition { .. } => (StatusCode::CONFLICT, "invalid_run_transition"),
        AiRunError::InvalidToken => (StatusCode::BAD_REQUEST, "invalid_confirm_token"),
        AiRunError::InvalidSessionId(_) => (StatusCode::BAD_REQUEST, "invalid_session_id"),
        AiRunError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "ai_internal"),
    };
    json_error_response(status, code, error.to_string())
}

/// 防止未来重构把 `RunStatus` 的终态语义改坏。
#[cfg(test)]
mod tests {
    use crate::ai::run::RunStatus;

    #[test]
    fn terminal_status_is_stable() {
        assert!(RunStatus::Completed.is_terminal());
        assert!(RunStatus::Failed.is_terminal());
        assert!(RunStatus::Cancelled.is_terminal());
        assert!(!RunStatus::Running.is_terminal());
        assert!(!RunStatus::AwaitingApproval.is_terminal());
        assert!(!RunStatus::Queued.is_terminal());
        assert!(!RunStatus::Suspended.is_terminal());
    }
}
