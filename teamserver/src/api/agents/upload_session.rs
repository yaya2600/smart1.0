//! 流式上传 REST 端点：init → chunk* → commit → status。
//!
//! 与旧 `/agents/{id}/upload` 的关系：旧端点保留兼容，仍接收整份 base64；
//! 新端点把文件拆成多块，teamserver 落临时文件后由后台泵逐块入队，
//! 因此 master 端可以上传任意大小（只受磁盘与目标机内存限制）的文件。

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::app::TeamserverState;
use crate::database::{TransferRecord, TransferStatus};
use crate::websocket::upload_session::{UploadSessionView, spawn_upload_pump};
use crate::{
    AuditResultStatus, audit_details, authorize_agent_group_access, authorize_listener_access,
    parameter_object,
};

use super::super::{
    TaskAgentApiAccess, next_task_id, now_rfc3339, parse_api_agent_id, record_audit_entry,
};
use super::AgentApiError;

/// `POST /agents/{id}/upload/init` 请求体。
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub(crate) struct UploadInitRequest {
    /// 目标机远端路径。
    pub(crate) remote_path: String,
    /// 文件总字节数。
    pub(crate) size_bytes: u64,
    /// 操作员本机路径，仅用于历史展示；可为空。
    #[serde(default)]
    pub(crate) local_path: String,
}

/// `POST /agents/{id}/upload/init` 响应。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct UploadInitResponse {
    /// 会话 id，后续 chunk/commit/status 都要带上。
    pub(crate) upload_id: String,
    /// 单块最大字节数。
    pub(crate) chunk_size: u64,
    /// 分块总数（含收尾任务）。
    pub(crate) total_chunks: usize,
    /// 已接收字节数（初始为 0）。
    pub(crate) received: u64,
}

/// `POST .../chunk` 请求体。
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub(crate) struct UploadChunkRequest {
    /// 本块在文件中的起始偏移。
    pub(crate) offset: u64,
    /// 本块内容的 base64 文本。
    pub(crate) data: String,
}

/// `POST .../chunk` 响应。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct UploadChunkResponse {
    /// 会话 id。
    pub(crate) upload_id: String,
    /// 已接收字节数。
    pub(crate) received: u64,
    /// 文件总字节数。
    pub(crate) total_size: u64,
    /// true=文件已收齐，可以 commit。
    pub(crate) done: bool,
}

/// `POST .../commit` 响应（202）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct UploadCommitResponse {
    /// 会话 id。
    pub(crate) upload_id: String,
    /// 目标 agent（十六进制）。
    pub(crate) agent_id: String,
    /// 关联 task id，可用 `/agents/{id}/output` 轮询回执。
    pub(crate) task_id: String,
    /// 已入队任务数（后台泵异步补齐）。
    pub(crate) queued_jobs: usize,
}

/// `GET .../status` 响应。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct UploadStatusResponse {
    /// 会话 id。
    pub(crate) upload_id: String,
    /// receiving / running / completed / failed / cancelled。
    pub(crate) state: String,
    /// 已接收（或已入队）字节数。
    pub(crate) received: u64,
    /// 文件总字节数。
    pub(crate) total_size: u64,
    /// 已入队分块数。
    pub(crate) enqueued_chunks: usize,
    /// 分块总数（含收尾任务）。
    pub(crate) total_chunks: usize,
    /// 关联 task id。
    pub(crate) task_id: Option<String>,
    /// 失败原因。
    pub(crate) error: Option<String>,
    /// 远端路径。
    pub(crate) remote_path: String,
}

/// 校验 agent 访问权限（与旧上传端点保持一致）。
async fn authorize_agent(
    state: &TeamserverState,
    identity: &TaskAgentApiAccess,
    agent_id: u32,
) -> Result<(), AgentApiError> {
    authorize_agent_group_access(&state.database, &identity.key_id, agent_id).await?;
    if let Some(listener_name) = state.agent_registry.listener_name(agent_id).await {
        authorize_listener_access(&state.database, &identity.key_id, &listener_name).await?;
    }
    Ok(())
}

/// 从会话视图构造状态响应。
fn status_from_view(view: UploadSessionView) -> UploadStatusResponse {
    UploadStatusResponse {
        upload_id: view.upload_id,
        state: view.state,
        received: view.received,
        total_size: view.total_size,
        enqueued_chunks: view.enqueued_chunks,
        total_chunks: view.total_chunks,
        task_id: view.task_id,
        error: view.error,
        remote_path: view.remote_path,
    }
}

#[utoipa::path(
    post,
    path = "/agents/{id}/upload/init",
    context_path = "/api/v1",
    tag = "agents",
    security(("api_key" = [])),
    params(("id" = String, Path, description = "Agent id in hex (with optional 0x prefix)")),
    request_body = UploadInitRequest,
    responses(
        (status = 200, description = "Upload session created", body = UploadInitResponse),
        (status = 400, description = "Invalid agent id or payload", body = super::super::ApiErrorBody),
        (status = 401, description = "Missing or invalid API key", body = super::super::ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = super::super::ApiErrorBody),
        (status = 404, description = "Agent not found", body = super::super::ApiErrorBody)
    )
)]
pub(crate) async fn upload_init(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Path(id): Path<String>,
    Json(body): Json<UploadInitRequest>,
) -> Result<Json<UploadInitResponse>, AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;
    authorize_agent(&state, &identity, agent_id).await?;
    if body.remote_path.trim().is_empty() {
        return Err(
            crate::websocket::AgentCommandError::MissingField { field: "remote_path" }.into()
        );
    }

    let view = state
        .upload_sessions
        .create(agent_id, identity.key_id.clone(), body.remote_path.clone(), body.size_bytes)
        .await?;

    // 先落一条 pending 历史，界面在传输过程中就能看到任务。
    let record = TransferRecord {
        id: None,
        agent_id,
        direction: "upload".to_owned(),
        local_path: body.local_path,
        remote_path: body.remote_path.clone(),
        size_bytes: i64::try_from(body.size_bytes).ok(),
        transferred_bytes: 0,
        status: TransferStatus::Pending.as_str().to_owned(),
        error: None,
        task_id: None,
        operator: Some(identity.key_id.clone()),
        created_at: now_rfc3339(),
        finished_at: None,
    };
    let transfer_id = state.database.transfers().create(&record).await?;
    state.upload_sessions.set_transfer_id(&view.upload_id, Some(transfer_id)).await?;

    record_audit_entry(
        &state.database,
        &state.webhooks,
        &identity.key_id,
        "agent.upload.init",
        "agent",
        Some(format!("{agent_id:08X}")),
        audit_details(
            AuditResultStatus::Success,
            Some(agent_id),
            Some("upload"),
            Some(parameter_object([
                ("upload_id", serde_json::Value::String(view.upload_id.clone())),
                ("remote_path", serde_json::Value::String(body.remote_path)),
                ("size_bytes", serde_json::Value::from(body.size_bytes)),
            ])),
        ),
    )
    .await;

    Ok(Json(UploadInitResponse {
        upload_id: view.upload_id,
        chunk_size: view.chunk_size,
        total_chunks: view.total_chunks,
        received: view.received,
    }))
}

#[utoipa::path(
    post,
    path = "/agents/{id}/upload/{upload_id}/chunk",
    context_path = "/api/v1",
    tag = "agents",
    security(("api_key" = [])),
    params(
        ("id" = String, Path, description = "Agent id in hex"),
        ("upload_id" = String, Path, description = "Upload session id")
    ),
    request_body = UploadChunkRequest,
    responses(
        (status = 200, description = "Chunk stored", body = UploadChunkResponse),
        (status = 400, description = "Invalid chunk", body = super::super::ApiErrorBody),
        (status = 404, description = "Upload session not found", body = super::super::ApiErrorBody)
    )
)]
pub(crate) async fn upload_chunk(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Path((id, upload_id)): Path<(String, String)>,
    Json(body): Json<UploadChunkRequest>,
) -> Result<Json<UploadChunkResponse>, AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;
    authorize_agent(&state, &identity, agent_id).await?;
    // 会话归属在 store 内校验，避免操作员拿到别人的 upload_id 继续写入。
    let snapshot = state.upload_sessions.snapshot(&upload_id).await?;
    if snapshot.agent_id != agent_id {
        return Err(crate::websocket::UploadSessionError::NotFound.into());
    }
    let data = BASE64.decode(body.data.as_bytes()).map_err(|_| {
        crate::websocket::AgentCommandError::InvalidBase64Field {
            field: "data".to_owned(),
            message: "invalid base64".to_owned(),
        }
    })?;
    let view = state
        .upload_sessions
        .append_chunk(&upload_id, &identity.key_id, body.offset, &data)
        .await?;
    Ok(Json(UploadChunkResponse {
        upload_id: view.upload_id,
        received: view.received,
        total_size: view.total_size,
        done: view.received >= view.total_size,
    }))
}

#[utoipa::path(
    post,
    path = "/agents/{id}/upload/{upload_id}/commit",
    context_path = "/api/v1",
    tag = "agents",
    security(("api_key" = [])),
    params(
        ("id" = String, Path, description = "Agent id in hex"),
        ("upload_id" = String, Path, description = "Upload session id")
    ),
    responses(
        (status = 202, description = "Upload queued", body = UploadCommitResponse),
        (status = 400, description = "Upload incomplete", body = super::super::ApiErrorBody),
        (status = 404, description = "Upload session not found", body = super::super::ApiErrorBody)
    )
)]
pub(crate) async fn upload_commit(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Path((id, upload_id)): Path<(String, String)>,
) -> Result<(StatusCode, Json<UploadCommitResponse>), AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;
    authorize_agent(&state, &identity, agent_id).await?;
    let view = state.upload_sessions.prepare_commit(&upload_id, &identity.key_id).await?;
    if view.agent_id != format!("{agent_id:08X}") {
        return Err(crate::websocket::UploadSessionError::NotFound.into());
    }

    let task_id = next_task_id();
    let snapshot = state.upload_sessions.snapshot(&upload_id).await?;
    state.upload_sessions.attach_task(&upload_id, &task_id, snapshot.transfer_id).await?;
    if let Some(transfer_id) = snapshot.transfer_id {
        state
            .database
            .transfers()
            .attach_task(transfer_id, &task_id, TransferStatus::Running)
            .await?;
    }

    // 后台泵异步入队；HTTP 立即返回 202，避免大文件把请求拖到超时。
    spawn_upload_pump(state.clone(), upload_id.clone());

    record_audit_entry(
        &state.database,
        &state.webhooks,
        &identity.key_id,
        "agent.upload.commit",
        "agent",
        Some(format!("{agent_id:08X}")),
        audit_details(
            AuditResultStatus::Success,
            Some(agent_id),
            Some("upload"),
            Some(parameter_object([
                ("upload_id", serde_json::Value::String(upload_id.clone())),
                ("task_id", serde_json::Value::String(task_id.clone())),
                ("size_bytes", serde_json::Value::from(view.total_size)),
            ])),
        ),
    )
    .await;

    Ok((
        StatusCode::ACCEPTED,
        Json(UploadCommitResponse {
            upload_id,
            agent_id: format!("{agent_id:08X}"),
            task_id,
            queued_jobs: 0,
        }),
    ))
}

#[utoipa::path(
    get,
    path = "/agents/{id}/upload/{upload_id}/status",
    context_path = "/api/v1",
    tag = "agents",
    security(("api_key" = [])),
    params(
        ("id" = String, Path, description = "Agent id in hex"),
        ("upload_id" = String, Path, description = "Upload session id")
    ),
    responses(
        (status = 200, description = "Upload session status", body = UploadStatusResponse),
        (status = 404, description = "Upload session not found", body = super::super::ApiErrorBody)
    )
)]
pub(crate) async fn upload_status(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Path((id, upload_id)): Path<(String, String)>,
) -> Result<Json<UploadStatusResponse>, AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;
    authorize_agent(&state, &identity, agent_id).await?;
    let snapshot = state.upload_sessions.snapshot(&upload_id).await?;
    if snapshot.operator != identity.key_id || snapshot.agent_id != agent_id {
        return Err(crate::websocket::UploadSessionError::Forbidden.into());
    }

    let mut view = state.upload_sessions.view(&upload_id).await?;
    // 上传完成信号来自 agent 回调（`handle_upload`），它会先写传输历史；
    // 这里读取历史终态并同步会话状态，避免前端永远看到 running。
    if view.state == "running" {
        if let Some(task_id) = view.task_id.as_deref() {
            if !task_id.is_empty() {
                if let Some(record) = state.database.transfers().get_by_task_id(task_id).await? {
                    match record.status.as_str() {
                        "success" => {
                            state.upload_sessions.mark_completed(&upload_id).await;
                            view.state = "completed".to_owned();
                        }
                        "failed" => {
                            state
                                .upload_sessions
                                .mark_failed(
                                    &upload_id,
                                    record.error.as_deref().unwrap_or("上传失败"),
                                )
                                .await;
                            view.state = "failed".to_owned();
                            view.error = record.error;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    Ok(Json(status_from_view(view)))
}

#[utoipa::path(
    delete,
    path = "/agents/{id}/upload/{upload_id}",
    context_path = "/api/v1",
    tag = "agents",
    security(("api_key" = [])),
    params(
        ("id" = String, Path, description = "Agent id in hex"),
        ("upload_id" = String, Path, description = "Upload session id")
    ),
    responses(
        (status = 204, description = "Upload cancelled"),
        (status = 404, description = "Upload session not found", body = super::super::ApiErrorBody)
    )
)]
pub(crate) async fn upload_cancel(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Path((id, upload_id)): Path<(String, String)>,
) -> Result<StatusCode, AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;
    authorize_agent(&state, &identity, agent_id).await?;
    let snapshot = state.upload_sessions.snapshot(&upload_id).await?;
    if snapshot.agent_id != agent_id {
        return Err(crate::websocket::UploadSessionError::NotFound.into());
    }
    state.upload_sessions.cancel(&upload_id, &identity.key_id).await?;
    if let Some(transfer_id) = snapshot.transfer_id {
        state
            .database
            .transfers()
            .update_status(
                transfer_id,
                TransferStatus::Cancelled,
                Some("操作员取消"),
                None,
                Some(&now_rfc3339()),
            )
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
