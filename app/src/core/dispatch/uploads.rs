//! 流式上传会话命令：init / chunk / commit / status / cancel。
//!
//! 旧实现是五个 REST 端点，文件内容以 base64 分块经 HTTP 传输；单进程化后
//! 参数直接来自工具调用 JSON，会话状态仍由 `UploadSessionStore` 持有，
//! 落盘、入队与回滚语义完全复用 core 层，不重建任何 HTTP 语义。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use smartlink_core::ai::types::ToolError;
use smartlink_core::database::{TransferRecord, TransferStatus};
use smartlink_core::parse_agent_id;
use smartlink_core::upload_session::{UploadPumpContext, UploadSessionError, spawn_upload_pump};
use smartlink_core::{next_task_id, now_rfc3339};
use tracing::info;

use super::{Core, LOCAL_ACTOR};

/// 命令分发入口；命令名不匹配时返回 `None`，交由上层继续匹配。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let result = match command {
        "agent.upload_init" => init(core, params).await,
        "agent.upload_chunk" => chunk(core, params).await,
        "agent.upload_commit" => commit(core, params).await,
        "agent.upload_status" => status(core, params).await,
        "agent.upload_cancel" => cancel(core, params).await,
        _ => return None,
    };
    Some(result)
}

/// 读取必填字符串参数；缺失时给出统一的参数错误。
fn param_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{key}`")))
}

/// 读取必填无符号整数参数。
fn param_u64(params: &Value, key: &str) -> Result<u64, ToolError> {
    params
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| ToolError::invalid(format!("缺少整数参数 `{key}`")))
}

/// 读取可选字符串参数；缺省或非字符串时返回 `None`。
fn param_opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// 解析路径里的 agent id；上传命令沿用旧 REST 的路径参数名 `id`。
fn agent_id_param(params: &Value) -> Result<u32, ToolError> {
    let raw = param_str(params, "id")?;
    parse_agent_id(raw)
        .map_err(|error| ToolError::invalid(format!("agent id `{raw}` 无效：{error}")))
}

/// 把上传会话错误映射为稳定的工具错误码。
fn map_upload_error(error: UploadSessionError) -> ToolError {
    match error {
        UploadSessionError::NotFound => ToolError::not_found("上传会话不存在或已过期"),
        UploadSessionError::Forbidden => ToolError::api("FORBIDDEN", "上传会话属于其他操作员"),
        UploadSessionError::NotReceiving => {
            ToolError::api("NOT_RECEIVING", "上传会话当前不接受分块")
        }
        UploadSessionError::OffsetMismatch { expected, actual } => {
            ToolError::invalid(format!("分块偏移不连续：期望 {expected}，实际 {actual}"))
        }
        UploadSessionError::ChunkOverflow => ToolError::invalid("分块超出声明的文件大小"),
        UploadSessionError::Incomplete { received, total } => {
            ToolError::invalid(format!("上传未完成：已收到 {received} / {total} 字节"))
        }
        UploadSessionError::TooLarge { size, limit } => {
            ToolError::invalid(format!("文件大小 {size} 字节超过单次上传上限 {limit} 字节"))
        }
        UploadSessionError::TooManySessions { limit } => {
            ToolError::invalid(format!("上传会话数已达上限 {limit} 个"))
        }
        UploadSessionError::QuotaExceeded { used, requested, limit } => {
            ToolError::invalid(format!(
                "上传临时空间不足：已用 {used} 字节，本次需要 {requested} 字节，上限 {limit} 字节"
            ))
        }
        UploadSessionError::Io(error) => {
            ToolError::api("IO_ERROR", format!("上传临时文件读写失败：{error}"))
        }
    }
}

/// 新建上传会话，并先落一条 pending 传输历史供界面展示。
async fn init(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = agent_id_param(params)?;
    let remote_path = param_str(params, "remote_path")?.trim().to_owned();
    if remote_path.is_empty() {
        return Err(ToolError::invalid("remote_path 不能为空"));
    }
    let size_bytes = param_u64(params, "size_bytes")?;
    let local_path = param_opt_str(params, "local_path").unwrap_or_default().to_owned();

    let view = core
        .uploads
        .create(agent_id, LOCAL_ACTOR.to_owned(), remote_path.clone(), size_bytes)
        .await
        .map_err(map_upload_error)?;

    // 历史记录与临时文件同时存在：会话被清理时历史仍能解释这次上传。
    let record = TransferRecord {
        id: None,
        agent_id,
        direction: "upload".to_owned(),
        local_path,
        remote_path,
        size_bytes: i64::try_from(size_bytes).ok(),
        transferred_bytes: 0,
        status: TransferStatus::Pending.as_str().to_owned(),
        error: None,
        task_id: None,
        operator: Some(LOCAL_ACTOR.to_owned()),
        created_at: now_rfc3339(),
        finished_at: None,
    };
    let transfer_id = core
        .db
        .transfers()
        .create(&record)
        .await
        .map_err(|error| ToolError::api("UPLOAD_TRANSFER_RECORD_FAILED", error.to_string()))?;
    core.uploads
        .set_transfer_id(&view.upload_id, Some(transfer_id))
        .await
        .map_err(map_upload_error)?;

    info!(upload_id = %view.upload_id, agent_id = %format!("{agent_id:08X}"), size_bytes, "上传会话已创建");
    Ok(json!({
        "upload_id": view.upload_id,
        "chunk_size": view.chunk_size,
        "total_chunks": view.total_chunks,
        "received": view.received,
    }))
}

/// 写入一个分块；偏移必须与已接收长度连续。
async fn chunk(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = agent_id_param(params)?;
    let upload_id = param_str(params, "upload_id")?.to_owned();
    let offset = param_u64(params, "offset")?;
    let encoded = param_str(params, "data")?;

    // 会话归属先校验，避免拿到别人的 upload_id 继续写入。
    let snapshot = core.uploads.snapshot(&upload_id).await.map_err(map_upload_error)?;
    if snapshot.agent_id != agent_id {
        return Err(ToolError::not_found("上传会话不存在或已过期"));
    }

    let data = BASE64
        .decode(encoded.as_bytes())
        .map_err(|error| ToolError::invalid(format!("`data` 不是合法 base64：{error}")))?;
    let view = core
        .uploads
        .append_chunk(&upload_id, LOCAL_ACTOR, offset, &data)
        .await
        .map_err(map_upload_error)?;

    Ok(json!({
        "upload_id": view.upload_id,
        "received": view.received,
        "total_size": view.total_size,
        "done": view.received >= view.total_size,
    }))
}

/// 收齐后提交：绑定 task id、更新历史状态并启动后台入队泵。
async fn commit(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = agent_id_param(params)?;
    let upload_id = param_str(params, "upload_id")?.to_owned();

    let view =
        core.uploads.prepare_commit(&upload_id, LOCAL_ACTOR).await.map_err(map_upload_error)?;
    if view.agent_id != format!("{agent_id:08X}") {
        return Err(ToolError::not_found("上传会话不存在或已过期"));
    }

    let task_id = next_task_id();
    let snapshot = core.uploads.snapshot(&upload_id).await.map_err(map_upload_error)?;
    core.uploads
        .attach_task(&upload_id, &task_id, snapshot.transfer_id)
        .await
        .map_err(map_upload_error)?;
    if let Some(transfer_id) = snapshot.transfer_id {
        core.db
            .transfers()
            .attach_task(transfer_id, &task_id, TransferStatus::Running)
            .await
            .map_err(|error| ToolError::api("UPLOAD_TRANSFER_ATTACH_FAILED", error.to_string()))?;
    }

    // 泵按块读取临时文件并异步入队，提交本身立即返回，避免大文件超时。
    spawn_upload_pump(
        UploadPumpContext {
            registry: core.agents.clone(),
            database: core.db.clone(),
            sessions: core.uploads.clone(),
        },
        upload_id.clone(),
    );

    info!(upload_id = %upload_id, task_id = %task_id, "上传会话已提交入队");
    Ok(json!({
        "upload_id": upload_id,
        "agent_id": format!("{agent_id:08X}"),
        "task_id": task_id,
        "queued_jobs": 0,
    }))
}

/// 查询会话状态；running 时用传输历史终态回填，避免界面永远停在 running。
async fn status(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = agent_id_param(params)?;
    let upload_id = param_str(params, "upload_id")?.to_owned();

    let snapshot = core.uploads.snapshot(&upload_id).await.map_err(map_upload_error)?;
    if snapshot.agent_id != agent_id {
        return Err(ToolError::api("FORBIDDEN", "上传会话属于其他操作员"));
    }

    let mut view = core.uploads.view(&upload_id).await.map_err(map_upload_error)?;
    if view.state == "running" {
        if let Some(task_id) = view.task_id.as_deref().filter(|id| !id.is_empty()) {
            if let Some(record) = core
                .db
                .transfers()
                .get_by_task_id(task_id)
                .await
                .map_err(|error| ToolError::api("UPLOAD_STATUS_FAILED", error.to_string()))?
            {
                match record.status.as_str() {
                    "success" => {
                        core.uploads.mark_completed(&upload_id).await;
                        view.state = "completed".to_owned();
                    }
                    "failed" => {
                        let reason = record.error.as_deref().unwrap_or("上传失败");
                        core.uploads.mark_failed(&upload_id, reason).await;
                        view.state = "failed".to_owned();
                        view.error = record.error;
                    }
                    _ => {}
                }
            }
        }
    }

    // 响应形状照抄旧 REST：不含 chunk_size。
    Ok(json!({
        "upload_id": view.upload_id,
        "state": view.state,
        "received": view.received,
        "total_size": view.total_size,
        "enqueued_chunks": view.enqueued_chunks,
        "total_chunks": view.total_chunks,
        "task_id": view.task_id,
        "error": view.error,
        "remote_path": view.remote_path,
    }))
}

/// 取消上传：删除会话与临时文件，并把传输历史标记为 cancelled。
async fn cancel(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = agent_id_param(params)?;
    let upload_id = param_str(params, "upload_id")?.to_owned();

    let snapshot = core.uploads.snapshot(&upload_id).await.map_err(map_upload_error)?;
    if snapshot.agent_id != agent_id {
        return Err(ToolError::not_found("上传会话不存在或已过期"));
    }
    core.uploads.cancel(&upload_id, LOCAL_ACTOR).await.map_err(map_upload_error)?;
    if let Some(transfer_id) = snapshot.transfer_id {
        let finished_at = now_rfc3339();
        core.db
            .transfers()
            .update_status(
                transfer_id,
                TransferStatus::Cancelled,
                Some("操作员取消"),
                None,
                Some(&finished_at),
            )
            .await
            .map_err(|error| ToolError::api("UPLOAD_TRANSFER_CANCEL_FAILED", error.to_string()))?;
    }

    info!(upload_id = %upload_id, "上传会话已取消");
    Ok(json!({ "cancelled": true }))
}
