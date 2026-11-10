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
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;
use tracing::info;

use crate::ai::knowledge::NewKnowledge;
use crate::ai::memory::{MemoryScope, MemorySource, MemoryTrust, NewMemory};
use crate::ai::run::{
    AiRunError, AiRuntime, RunEvent, RunEventBody, RunSnapshot, StartRequestOptions,
};
use crate::ai::session::SessionApi;
use ai_core::budget::BudgetTier;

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
    /// 显式预算档位：`standard` / `extended` / `deep`；留空时使用 profile 的 ContextTier。
    pub tier: Option<String>,
    /// `true` 等价于 `tier=deep`，优先级高于 `tier` 字段。
    pub deep: Option<bool>,
    /// 深读档的显式确认；`tier=deep`（或 `deep=true`）时必须为 `true`。
    pub deep_confirmed: Option<bool>,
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

/// 人工处置工具调用的请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct ResolveToolCallRequest {
    /// `retry` 允许重试；`abandon` 放弃该调用。
    pub action: String,
}

/// 返回给界面的工具调用视图；哈希等内部字段不暴露。
#[derive(Debug, serde::Serialize)]
struct ToolCallView {
    /// 调用 ID。
    call_id: String,
    /// 工具名。
    tool: String,
    /// 持久化状态。
    status: String,
    /// 占位时间（Unix 毫秒）。
    started_at_ms: u64,
    /// 完成时间；未回填为 null。
    finished_at_ms: Option<u64>,
}

/// 把持久化记录转成界面视图。
fn tool_call_views(records: Vec<crate::ai::run_store::ToolCallRecord>) -> Vec<ToolCallView> {
    records
        .into_iter()
        .map(|record| ToolCallView {
            call_id: record.call_id,
            tool: record.tool,
            status: record.status.as_str().to_owned(),
            started_at_ms: record.started_at_ms,
            finished_at_ms: record.finished_at_ms,
        })
        .collect()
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
    // 预算档位解析放在 handler 里：非法档位要返回 400，而不是落到通用内部错误。
    let tier = if body.deep == Some(true) {
        Some(BudgetTier::Deep)
    } else if let Some(raw) = body.tier.as_deref() {
        match BudgetTier::parse(raw) {
            Some(tier) => Some(tier),
            None => return ai_error_response(AiRunError::InvalidTier(raw.to_owned())),
        }
    } else {
        None
    };

    match state
        .api
        .ai_runtime()
        .start(
            body.instruction,
            access.key_id.clone(),
            access.role,
            StartRequestOptions {
                session_id: body.session_id,
                provider: body.provider,
                model: body.model,
                tier,
                deep_confirmed: body.deep_confirmed.unwrap_or(false),
            },
            session,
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
    headers: HeaderMap,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    // 标准 SSE 重连头优先于查询参数；两者都缺省时从头回放。
    let after = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .or(query.after);

    let ai = Arc::clone(state.api.ai_runtime());
    // 先订阅再补拉，避免订阅与快照之间新产生的事件丢失。
    let receiver = match ai.subscribe(&run_id, &access.key_id).await {
        Ok(receiver) => receiver,
        Err(error) => return ai_error_response(error),
    };
    let (snapshot, events, expired) = match ai.backfill_events(&run_id, &access.key_id, after).await
    {
        Ok(result) => result,
        Err(error) => return ai_error_response(error),
    };

    let mut pending = VecDeque::new();
    let mut last_seq = after;
    let mut finished = snapshot.status.is_terminal();
    if expired {
        pending.push_back(resync_sse(&snapshot, "events_expired"));
        // resync 自带完整快照（含当前保留的全部事件），客户端应用后无需再逐条回放。
        last_seq = snapshot.events.last().map_or(last_seq, |event| Some(event.seq));
    } else if events.is_empty() {
        finished = snapshot.status.is_terminal();
    } else {
        finished = false;
    }

    let state_stream = EventStream {
        receiver,
        replay: if expired { VecDeque::new() } else { events.into_iter().collect() },
        pending,
        last_seq,
        finished,
        ai,
        operator: access.key_id.clone(),
        run_id: run_id.clone(),
    };
    let stream = stream::unfold(state_stream, |mut state| async move {
        loop {
            if let Some(frame) = state.pending.pop_front() {
                return Some((Ok::<_, Infallible>(frame), state));
            }
            if let Some(event) = state.replay.pop_front() {
                if state.last_seq.is_some_and(|last| event.seq <= last) {
                    continue;
                }
                state.last_seq = Some(event.seq);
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
                    if state.last_seq.is_some_and(|last| event.seq <= last) {
                        continue;
                    }
                    state.last_seq = Some(event.seq);
                    if matches!(event.body, RunEventBody::Done { .. }) {
                        state.finished = true;
                    }
                    return Some((Ok::<_, Infallible>(to_sse_event(&event)), state));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    // 慢客户端的事件已被广播通道丢弃。先从内存/SQLite 补拉；
                    // 补不齐就发 resync，让客户端用快照重建，绝不静默继续。
                    info!(
                        run_id = %state.run_id,
                        skipped,
                        last_seq = ?state.last_seq,
                        "SSE 客户端滞后，开始补拉事件"
                    );
                    match state
                        .ai
                        .backfill_events(&state.run_id, &state.operator, state.last_seq)
                        .await
                    {
                        Ok((snapshot, events, expired)) => {
                            if expired {
                                state.pending.push_back(resync_sse(&snapshot, "events_expired"));
                                state.last_seq = snapshot
                                    .events
                                    .last()
                                    .map_or(state.last_seq, |event| Some(event.seq));
                                state.replay.clear();
                                state.finished = snapshot.status.is_terminal();
                            } else {
                                state.replay.extend(events.into_iter().filter(|event| {
                                    state.last_seq.is_none_or(|last| event.seq > last)
                                }));
                            }
                        }
                        Err(error) => {
                            // 补拉失败时先记录原因，再退回快照重建，避免静默丢事件。
                            info!(run_id = %state.run_id, %error, "SSE 事件补拉失败，改用快照重建");
                            let snapshot =
                                state.ai.snapshot(&state.run_id, &state.operator, None).await;
                            match snapshot {
                                Ok(snapshot) => {
                                    state.pending.push_back(resync_sse(&snapshot, "resync_failed"));
                                    state.last_seq = snapshot
                                        .events
                                        .last()
                                        .map_or(state.last_seq, |event| Some(event.seq));
                                    state.replay.clear();
                                    state.finished = snapshot.status.is_terminal();
                                }
                                Err(error) => {
                                    info!(run_id = %state.run_id, %error, "SSE 补拉与快照均失败，关闭连接");
                                    return None;
                                }
                            }
                        }
                    }
                }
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

/// `POST /ai/runs/{run_id}/resume`：从挂起状态恢复。
///
/// 恢复会新建一次 run，沿用旧 run 的会话与指令；旧 run 的未知调用不会重放。
pub(crate) async fn resume_run(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Extension(credential): Extension<SessionCredential>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path(run_id): Path<String>,
) -> Response {
    let client_ip = connect_info
        .map_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)), |Extension(ConnectInfo(addr))| addr);
    let session = SessionApi::new(
        api_routes(state.api.clone().with_auth_service(state.auth.clone()))
            .with_state(state.clone()),
        client_ip,
        credential,
    );
    match state.api.ai_runtime().resume(&run_id, &access.key_id, access.role, session).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `GET /ai/runs/{run_id}/tool-calls`：列出待人工处置的工具调用。
pub(crate) async fn list_tool_calls(
    State(state): State<TeamserverState>,
    access: ReadApiAccess,
    Path(run_id): Path<String>,
) -> Response {
    match state.api.ai_runtime().unresolved_tool_calls(&run_id, &access.key_id).await {
        Ok(calls) => {
            Json(json!({ "run_id": run_id, "calls": tool_call_views(calls) })).into_response()
        }
        Err(error) => ai_error_response(error),
    }
}

/// `POST /ai/runs/{run_id}/tool-calls/{call_id}`：人工重试或放弃未知调用。
pub(crate) async fn resolve_tool_call(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Path((run_id, call_id)): Path<(String, String)>,
    body: Result<Json<ResolveToolCallRequest>, JsonRejection>,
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
    let retry = match body.action.as_str() {
        "retry" => true,
        "abandon" => false,
        other => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_action",
                format!("action 只能是 retry 或 abandon，收到 {other}"),
            );
        }
    };
    match state.api.ai_runtime().resolve_tool_call(&run_id, &access.key_id, &call_id, retry).await {
        Ok(calls) => {
            Json(json!({ "run_id": run_id, "calls": tool_call_views(calls) })).into_response()
        }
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

/// `POST /ai/runs/{run_id}/deny`：拒绝待审批批次，批次内动作一个都不执行。
///
/// 与 `cancel` 的区别在审计语义：`deny` 只否定“这一批危险动作”，
/// run 以 `confirm_denied` 收尾；`cancel` 表示停掉整个任务。
pub(crate) async fn deny_run(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Path(run_id): Path<String>,
) -> Response {
    match state.api.ai_runtime().deny(&run_id, &access.key_id).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `GET /ai/pending`：列出当前操作员所有仍有效、等待确认的动作批次。
///
/// 只返回自己发起的 run；令牌过期或 run 已不在待审批状态的批次直接过滤。
pub(crate) async fn list_pending(
    State(state): State<TeamserverState>,
    access: ReadApiAccess,
) -> Response {
    match state.api.ai_runtime().pending_for(&access.key_id).await {
        Ok(runs) => Json(json!({ "runs": runs })).into_response(),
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

/// `GET /ai/skills`：列出已加载的领域手册摘要与被拒条目。
///
/// 只返回元数据与哈希，正文不外泄；被拒条目带中文原因，便于运维排查。
pub(crate) async fn get_skills(
    State(state): State<TeamserverState>,
    _access: ReadApiAccess,
) -> Response {
    Json(state.api.ai_runtime().skills_listing()).into_response()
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

/// 记忆接口的公共查询参数。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct MemoryQuery {
    /// 作用域：run / agent / engagement / global（接受 session / project 别名）；
    /// 缺省 engagement（个人使用下的共享池）。
    pub scope: Option<String>,
    /// 作用域键：run 传 run_id、agent 传 agent_id、engagement 缺省 `default`。
    pub scope_key: Option<String>,
    /// 返回条数；缺省 50，服务端最多 200。
    pub limit: Option<usize>,
}

/// 写入记忆的请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct InsertMemoryRequest {
    /// 作用域：run / agent / engagement / global（接受 session / project 别名）；
    /// 缺省 engagement。
    pub scope: Option<String>,
    /// 作用域键；规则同查询参数。
    pub scope_key: Option<String>,
    /// 归属 agent；engagement 作用域可省略。
    pub agent_id: Option<String>,
    /// 可信度：trusted / untrusted；缺省 untrusted，宁可多疑。
    pub trust: Option<String>,
    /// 记忆标题；必填，同作用域内唯一。
    pub title: String,
    /// 记忆正文；必填。
    pub content: String,
    /// 记忆类型：fact / preference / procedure / outcome；缺省 fact。
    #[serde(default)]
    pub kind: Option<String>,
    /// 置信度 0..1；缺省 0.5，越界值由存储层夹紧。
    #[serde(default)]
    pub confidence: Option<f64>,
    /// 证据来源：evidence id 或人工说明；可空。
    #[serde(default)]
    pub provenance: Option<String>,
    /// 产生该记忆的 run id；手工写入可空。
    #[serde(default)]
    pub source_run_id: Option<String>,
}

/// 记忆接口的作用域键缺省值：engagement 全共享一个池。
const DEFAULT_ENGAGEMENT_SCOPE_KEY: &str = "default";
/// 记忆接口未指定条数时的默认返回量。
const DEFAULT_MEMORY_LIMIT: usize = 50;

/// 解析作用域：未知值直接报 400，不静默降级到 run。
///
/// 错误统一用 `Box<Response>` 传递：`Response` 本身体型较大，直接放进 `Result` 会让每个
/// 解析函数都背上 128 字节以上的返回值，触发 clippy 的 result_large_err。
fn parse_memory_scope(raw: Option<&str>) -> Result<MemoryScope, Box<Response>> {
    // 接口层接受 M5 计划里的 session / project 别名；落库仍是 run / engagement，
    // 旧数据与旧客户端都不需要迁移。
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(MemoryScope::Engagement),
        Some("run" | "session") => Ok(MemoryScope::Run),
        Some("agent") => Ok(MemoryScope::Agent),
        Some("engagement" | "project") => Ok(MemoryScope::Engagement),
        Some("global") => Ok(MemoryScope::Global),
        Some(other) => Err(Box::new(json_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_scope",
            format!(
                "未知作用域 `{other}`，只能是 run(session) / agent / engagement(project) / global"
            ),
        ))),
    }
}

/// 解析作用域键：engagement 缺省 `default`，其它作用域必须显式给出。
fn resolve_memory_scope_key(
    scope: MemoryScope,
    raw: Option<&str>,
) -> Result<String, Box<Response>> {
    let given = raw.map(str::trim).filter(|value| !value.is_empty());
    match (scope, given) {
        // engagement 与 global 都只有一个固定桶；显式传入的键被忽略而不是报错，
        // 兼容旧客户端习惯性带上 scope_key=default 的调用。
        (MemoryScope::Engagement | MemoryScope::Global, _) => {
            Ok(DEFAULT_ENGAGEMENT_SCOPE_KEY.to_owned())
        }
        (_, Some(key)) => Ok(key.to_owned()),
        (_, None) => Err(Box::new(json_error_response(
            StatusCode::BAD_REQUEST,
            "missing_scope_key",
            "run / agent 作用域必须提供 scope_key",
        ))),
    }
}

/// 从查询参数里一次解析出（作用域，作用域键）。
fn memory_target(query: &MemoryQuery) -> Result<(MemoryScope, String), Box<Response>> {
    let scope = parse_memory_scope(query.scope.as_deref())?;
    let key = resolve_memory_scope_key(scope, query.scope_key.as_deref())?;
    Ok((scope, key))
}

/// `GET /ai/memory`：按作用域列出记忆。
pub(crate) async fn list_memory(
    State(state): State<TeamserverState>,
    _access: ReadApiAccess,
    Query(query): Query<MemoryQuery>,
) -> Response {
    let (scope, scope_key) = match memory_target(&query) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match state
        .api
        .ai_runtime()
        .memory_list(scope, &scope_key, query.limit.unwrap_or(DEFAULT_MEMORY_LIMIT))
        .await
    {
        Ok(entries) => Json(json!({ "entries": entries })).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// `POST /ai/memory`：操作员手工写入一条记忆（来源固定为 user）。
pub(crate) async fn insert_memory(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    body: Result<Json<InsertMemoryRequest>, JsonRejection>,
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
    let scope = match parse_memory_scope(body.scope.as_deref()) {
        Ok(scope) => scope,
        Err(response) => return *response,
    };
    let scope_key = match resolve_memory_scope_key(scope, body.scope_key.as_deref()) {
        Ok(key) => key,
        Err(response) => return *response,
    };
    let agent_id = body.agent_id.unwrap_or_default();
    let trust = MemoryTrust::parse(body.trust.as_deref().unwrap_or("untrusted"));
    let entry = NewMemory {
        title: body.title,
        content: body.content,
        kind: body.kind.unwrap_or_default(),
        confidence: body.confidence,
        provenance: body.provenance.unwrap_or_default(),
        source_run_id: body.source_run_id.unwrap_or_default(),
    };
    match state
        .api
        .ai_runtime()
        .memory_write(
            scope,
            &scope_key,
            &agent_id,
            entry,
            MemorySource::User,
            trust,
            &access.key_id,
        )
        .await
    {
        Ok(saved) => {
            info!(operator = %access.key_id, id = saved.id, scope = scope.as_str(), "写入 AI 记忆");
            Json(saved).into_response()
        }
        Err(error) => ai_error_response(error),
    }
}

/// `DELETE /ai/memory/{id}`：按作用域删除一条记忆。
pub(crate) async fn delete_memory(
    State(state): State<TeamserverState>,
    access: TaskAgentApiAccess,
    Path(id): Path<i64>,
    Query(query): Query<MemoryQuery>,
) -> Response {
    let (scope, scope_key) = match memory_target(&query) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match state.api.ai_runtime().memory_delete(scope, &scope_key, id, &access.key_id).await {
        Ok(deleted) => {
            info!(operator = %access.key_id, id, deleted, "删除 AI 记忆");
            Json(json!({ "deleted": deleted })).into_response()
        }
        Err(error) => ai_error_response(error),
    }
}

/// `GET /ai/memory/export`：导出整个作用域，带版本号。
pub(crate) async fn export_memory(
    State(state): State<TeamserverState>,
    _access: ReadApiAccess,
    Query(query): Query<MemoryQuery>,
) -> Response {
    let (scope, scope_key) = match memory_target(&query) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match state.api.ai_runtime().memory_export(scope, &scope_key).await {
        Ok(payload) => Json(payload).into_response(),
        Err(error) => ai_error_response(error),
    }
}

/// 历史链查询参数：在公共参数上加一个必填标题。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct MemoryHistoryQuery {
    /// 作用域：run / agent / engagement / global（接受 session / project 别名）。
    pub scope: Option<String>,
    /// 作用域键；规则同 `GET /ai/memory`。
    pub scope_key: Option<String>,
    /// 要回溯的记忆标题；必填，空串按缺少参数处理。
    pub title: Option<String>,
    /// 返回条数；缺省 50，服务端最多 200。
    pub limit: Option<usize>,
}

/// `GET /ai/memory/history`：回溯某个标题的版本链（含被覆盖的旧值）。
///
/// 列表接口只返回当前有效值；同标题新值覆盖旧值时旧行被标 `superseded_by`，
/// 需要看「以前记的是什么」就走这里。墓碑（软删除）也会出现在链里，
/// 行为与审计口径一致。
pub(crate) async fn memory_history(
    State(state): State<TeamserverState>,
    _access: ReadApiAccess,
    Query(query): Query<MemoryHistoryQuery>,
) -> Response {
    let target = MemoryQuery { scope: query.scope, scope_key: query.scope_key, limit: query.limit };
    let (scope, scope_key) = match memory_target(&target) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    let title = match query.title.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
        Some(title) => title,
        None => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "missing_title",
                "历史链查询必须提供 title",
            );
        }
    };
    match state
        .api
        .ai_runtime()
        .memory_history(scope, &scope_key, title, query.limit.unwrap_or(DEFAULT_MEMORY_LIMIT))
        .await
    {
        Ok(entries) => Json(json!({
            "scope": scope.as_str(),
            "scope_key": scope_key,
            "title": title,
            "entries": entries,
        }))
        .into_response(),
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
    /// 待发送的 `resync` 帧（补拉失败或水位过期时使用）。
    pending: VecDeque<Event>,
    /// 已发送的最大序号；`None` 表示尚未发送任何事件。
    last_seq: Option<u64>,
    /// 是否已经发出终态事件。
    finished: bool,
    /// 运行时句柄，用于 `Lagged` 后补拉。
    ai: Arc<AiRuntime>,
    /// 发起该 run 的操作员；补拉和快照都必须继续通过归属校验。
    operator: String,
    /// run ID。
    run_id: String,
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
        RunEventBody::Resumed { .. } => "resumed",
    };
    let payload = serde_json::to_string(event).unwrap_or_else(|error| {
        serde_json::json!({
            "type": "error",
            "code": "SERIALIZE_FAILED",
            "message": error.to_string(),
        })
        .to_string()
    });
    Event::default().id(event.seq.to_string()).event(name).data(payload)
}

/// 构造 `resync` 帧：告诉客户端事件已过期或补拉失败，并附带完整快照。
///
/// 该帧没有 `id`，因为 `id` 必须是可续传的事件序号；客户端只按 snapshot
/// 覆盖状态，不把它当成普通 run 事件写进时间线。
fn resync_sse(snapshot: &RunSnapshot, reason: &str) -> Event {
    let payload = json!({
        "type": "resync",
        "reason": reason,
        "snapshot": snapshot,
    })
    .to_string();
    Event::default().event("resync").data(payload)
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
        AiRunError::InvalidTier(_) => (StatusCode::BAD_REQUEST, "invalid_tier"),
        AiRunError::DeepNotConfirmed => (StatusCode::BAD_REQUEST, "deep_not_confirmed"),
        AiRunError::BudgetPreExceeded { .. } => (StatusCode::BAD_REQUEST, "budget_exceeded"),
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
