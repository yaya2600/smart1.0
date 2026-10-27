//! 内置 AI 的 REST 控制面。
//!
//! master 用这里的接口发起自然语言任务、轮询/订阅事件、确认危险动作。
//! 所有路由都挂在 `/api/v1` 的鉴权中间件之后，因此 `Extension<ApiIdentity>`
//! 与 `Extension<SessionCredential>` 一定来自真实登录身份；AI 自己不会成为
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
use tokio::sync::broadcast;

use crate::ai::run::{AiRunError, RunEvent, RunEventBody};
use crate::ai::session::SessionApi;
use crate::api::errors::json_error_response;
use crate::api::session::SessionCredential;
use crate::api::{ApiIdentity, api_routes};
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
    Extension(identity): Extension<ApiIdentity>,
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
            identity.key_id,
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
    Path(run_id): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    match state.api.ai_runtime().snapshot(&run_id, query.after).await {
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
    Path(run_id): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    let ai = state.api.ai_runtime();
    let receiver = match ai.subscribe(&run_id).await {
        Ok(receiver) => receiver,
        Err(error) => return ai_error_response(error),
    };
    let snapshot = match ai.snapshot(&run_id, query.after).await {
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
    Extension(identity): Extension<ApiIdentity>,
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
        .confirm(&run_id, &identity.key_id, &body.token, approve_for_run)
        .await
    {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `POST /ai/runs/{run_id}/cancel`：取消 run。
pub(crate) async fn cancel_run(
    State(state): State<TeamserverState>,
    Extension(identity): Extension<ApiIdentity>,
    Path(run_id): Path<String>,
) -> Response {
    match state.api.ai_runtime().cancel(&run_id, &identity.key_id).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `GET /ai/status`：给 master 判断是否显示 AI 入口。
pub(crate) async fn get_status(State(state): State<TeamserverState>) -> Response {
    Json(state.api.ai_runtime().status_view()).into_response()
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
        assert!(RunStatus::Done.is_terminal());
        assert!(RunStatus::Failed.is_terminal());
        assert!(RunStatus::Cancelled.is_terminal());
        assert!(!RunStatus::Running.is_terminal());
        assert!(!RunStatus::WaitingConfirm.is_terminal());
    }
}
