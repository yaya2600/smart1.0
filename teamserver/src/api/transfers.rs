//! 传输历史 REST 端点：分页查询与清空。
//!
//! 为什么放在独立模块：传输历史是文件页的持久化数据源，
//! 与 loot（下载产物）和 jobs（任务队列）语义不同，不能混在同一组路由里。

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::{IntoParams, ToSchema};

use crate::app::TeamserverState;
use crate::database::{TransferFilter, TransferRecord, TransferStatus};
use crate::{AuthorizationError, TeamserverError};

use super::agents::{authorize_agent_access, operator_may_access_agent};
use super::{AdminApiAccess, ReadApiAccess, json_error_response, record_audit_entry};
use crate::{AuditResultStatus, parameter_object};

/// 访问过滤后最多扫描的行数：与 loot 的 ACL 过滤上限保持一致，
/// 避免单个查询把整张历史表读进内存。
const TRANSFER_ACL_ROW_CAP: i64 = 5_000;

/// 默认每页条数。
const DEFAULT_LIMIT: usize = 50;

/// 每页条数上限。
const MAX_LIMIT: usize = 200;

/// 一条传输历史的 REST 表示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct TransferSummary {
    /// 数据库主键。
    id: i64,
    /// 目标 agent，8 位十六进制。
    agent_id: String,
    /// `upload` 或 `download`。
    direction: String,
    /// 操作员本机路径；下载时可能为空（落盘目录由客户端决定）。
    local_path: String,
    /// 目标机远端路径。
    remote_path: String,
    /// 文件总字节数；未知时为 null。
    size_bytes: Option<i64>,
    /// 已传输字节数。
    transferred_bytes: i64,
    /// pending / running / success / failed / cancelled。
    status: String,
    /// 失败原因。
    error: Option<String>,
    /// 关联 task id。
    task_id: Option<String>,
    /// 发起操作的操作员。
    operator: Option<String>,
    /// 创建时间（UTC RFC 3339）。
    created_at: String,
    /// 终态时间（UTC RFC 3339）。
    finished_at: Option<String>,
}

/// 分页结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct TransferPage {
    /// 可见记录总数。
    total: usize,
    /// 本页条数上限。
    limit: usize,
    /// 本页偏移。
    offset: usize,
    /// 本页记录，按创建时间倒序。
    items: Vec<TransferSummary>,
}

/// 查询参数。
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
pub(super) struct TransferQuery {
    /// 仅返回该 agent（十六进制，可带 0x 前缀）。
    agent_id: Option<String>,
    /// 仅返回该方向：upload / download。
    direction: Option<String>,
    /// 仅返回该状态。
    status: Option<String>,
    /// 每页条数，默认 50，上限 200。
    limit: Option<usize>,
    /// 偏移量。
    offset: Option<usize>,
}

impl TransferQuery {
    /// 归一化后的每页条数。
    fn limit(&self) -> usize {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
    }

    /// 归一化后的偏移。
    fn offset(&self) -> usize {
        self.offset.unwrap_or_default()
    }
}

/// 传输历史接口错误。
#[derive(Debug, Error)]
pub(super) enum TransferApiError {
    /// 数据库或授权层错误。
    #[error("{0}")]
    Teamserver(#[from] TeamserverError),
    /// 授权失败。
    #[error("{0}")]
    Authorization(#[from] AuthorizationError),
    /// agent id 不是合法十六进制。
    #[error("invalid agent id `{value}`")]
    InvalidAgentId { value: String },
    /// direction 取值非法。
    #[error("invalid direction `{value}` (expected upload or download)")]
    InvalidDirection { value: String },
    /// status 取值非法。
    #[error("invalid status `{value}`")]
    InvalidStatus { value: String },
    /// 指定 id 的历史记录不存在。
    #[error("transfer `{id}` not found")]
    NotFound { id: i64 },
}

impl IntoResponse for TransferApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Authorization(err) => err.into_response(),
            other => {
                let (status, code) = match &other {
                    Self::InvalidAgentId { .. } => (StatusCode::BAD_REQUEST, "invalid_agent_id"),
                    Self::InvalidDirection { .. } => (StatusCode::BAD_REQUEST, "invalid_direction"),
                    Self::InvalidStatus { .. } => (StatusCode::BAD_REQUEST, "invalid_status"),
                    Self::NotFound { .. } => (StatusCode::NOT_FOUND, "transfer_not_found"),
                    Self::Teamserver(_) | Self::Authorization(_) => {
                        (StatusCode::INTERNAL_SERVER_ERROR, "transfer_api_error")
                    }
                };
                json_error_response(status, code, other.to_string())
            }
        }
    }
}

/// 把数据库记录转换为 REST 表示。
fn transfer_summary(record: TransferRecord) -> TransferSummary {
    TransferSummary {
        id: record.id.unwrap_or_default(),
        agent_id: format!("{:08X}", record.agent_id),
        direction: record.direction,
        local_path: record.local_path,
        remote_path: record.remote_path,
        size_bytes: record.size_bytes,
        transferred_bytes: record.transferred_bytes,
        status: record.status,
        error: record.error,
        task_id: record.task_id,
        operator: record.operator,
        created_at: record.created_at,
        finished_at: record.finished_at,
    }
}

/// 解析可选的 agent id。
fn parse_agent_id(value: Option<&str>) -> Result<Option<u32>, TransferApiError> {
    let Some(raw) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let trimmed = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
    u32::from_str_radix(trimmed, 16)
        .map(Some)
        .map_err(|_| TransferApiError::InvalidAgentId { value: raw.to_owned() })
}

/// 校验方向字符串。
fn parse_direction(value: Option<&str>) -> Result<Option<String>, TransferApiError> {
    let Some(raw) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match raw {
        "upload" | "download" => Ok(Some(raw.to_owned())),
        other => Err(TransferApiError::InvalidDirection { value: other.to_owned() }),
    }
}

/// 校验状态字符串。
fn parse_status(value: Option<&str>) -> Result<Option<String>, TransferApiError> {
    let Some(raw) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let allowed = [
        TransferStatus::Pending.as_str(),
        TransferStatus::Running.as_str(),
        TransferStatus::Success.as_str(),
        TransferStatus::Failed.as_str(),
        TransferStatus::Cancelled.as_str(),
    ];
    if allowed.contains(&raw) {
        Ok(Some(raw.to_owned()))
    } else {
        Err(TransferApiError::InvalidStatus { value: raw.to_owned() })
    }
}

#[utoipa::path(
    get,
    path = "/transfers",
    context_path = "/api/v1",
    tag = "transfers",
    security(("api_key" = [])),
    params(TransferQuery),
    responses(
        (status = 200, description = "Paginated transfer history", body = TransferPage),
        (status = 400, description = "Invalid filter value", body = super::ApiErrorBody),
        (status = 401, description = "Missing or invalid API key", body = super::ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = super::ApiErrorBody)
    )
)]
pub(super) async fn list_transfers(
    State(state): State<TeamserverState>,
    identity: ReadApiAccess,
    Query(query): Query<TransferQuery>,
) -> Result<Json<TransferPage>, TransferApiError> {
    let limit = query.limit();
    let offset = query.offset();
    let filter = TransferFilter {
        agent_id: parse_agent_id(query.agent_id.as_deref())?,
        direction: parse_direction(query.direction.as_deref())?,
        status: parse_status(query.status.as_deref())?,
        limit: Some(TRANSFER_ACL_ROW_CAP),
        offset: Some(0),
    };
    let repo = state.database.transfers();
    let rows = repo.list(&filter).await?;

    // 历史记录按 agent 归属做可见性过滤；分页在过滤之后执行，
    // 保证 total 反映调用者能看到的条数，而不是全表条数。
    let mut visible = Vec::with_capacity(rows.len());
    for record in rows {
        if !operator_may_access_agent(&state, &identity.key_id, record.agent_id).await {
            continue;
        }
        visible.push(transfer_summary(record));
    }
    let total = visible.len();
    let items = visible.into_iter().skip(offset).take(limit).collect();
    Ok(Json(TransferPage { total, limit, offset, items }))
}

#[utoipa::path(
    delete,
    path = "/transfers",
    context_path = "/api/v1",
    tag = "transfers",
    security(("api_key" = [])),
    responses(
        (status = 200, description = "Deleted transfer history rows"),
        (status = 401, description = "Missing or invalid API key", body = super::ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = super::ApiErrorBody)
    )
)]
pub(super) async fn clear_transfers(
    State(state): State<TeamserverState>,
    identity: AdminApiAccess,
) -> Result<Json<serde_json::Value>, TransferApiError> {
    let deleted = state.database.transfers().clear().await?;
    record_audit_entry(
        &state.database,
        &state.webhooks,
        &identity.key_id,
        "transfers.clear",
        "transfer",
        None,
        crate::audit_details(
            AuditResultStatus::Success,
            None,
            Some("transfer"),
            Some(parameter_object([("deleted", serde_json::Value::from(deleted))])),
        ),
    )
    .await;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

#[utoipa::path(
    delete,
    path = "/transfers/{id}",
    context_path = "/api/v1",
    tag = "transfers",
    security(("api_key" = [])),
    params(("id" = i64, Path, description = "Transfer row id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "Not found", body = super::ApiErrorBody)
    )
)]
pub(super) async fn delete_transfer(
    State(state): State<TeamserverState>,
    identity: ReadApiAccess,
    axum::extract::Path(id): axum::extract::Path<i64>,
) -> Result<StatusCode, TransferApiError> {
    let record =
        state.database.transfers().get(id).await?.ok_or(TransferApiError::NotFound { id })?;
    authorize_agent_access(&state, &identity.key_id, record.agent_id).await?;
    state.database.transfers().delete(id).await?;
    record_audit_entry(
        &state.database,
        &state.webhooks,
        &identity.key_id,
        "transfers.delete",
        "transfer",
        Some(id.to_string()),
        crate::audit_details(
            AuditResultStatus::Success,
            Some(record.agent_id),
            Some("transfer"),
            Some(parameter_object([("transfer_id", serde_json::Value::from(id))])),
        ),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}
