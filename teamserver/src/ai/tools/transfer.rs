//! `file_transfer`：上传与下载。

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::super::session::SessionApi;
use super::super::types::{ToolError, ToolOutcome};
use super::{
    Args, DEFAULT_INLINE_MAX_BYTES, DEFAULT_TRANSFER_TIMEOUT_SECS, MAX_TASK_TIMEOUT_SECS,
    MAX_UPLOAD_BYTES, POLL_INTERVAL_MS,
};

/// 上传方向关键字。
const DIRECTION_UPLOAD: &str = "upload";
/// 下载方向关键字。
const DIRECTION_DOWNLOAD: &str = "download";

/// 执行一次文件传输。
pub async fn run(api: &SessionApi, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let agent = reader.agent_id()?;
    let direction = reader.required_str("direction")?;
    let remote_path = reader.required_str("remote_path")?;
    let timeout = reader
        .optional_u64("timeout", 1, MAX_TASK_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TRANSFER_TIMEOUT_SECS);

    match direction {
        DIRECTION_UPLOAD => upload(api, &reader, &agent, remote_path, timeout).await,
        DIRECTION_DOWNLOAD => download(api, &reader, &agent, remote_path, timeout).await,
        other => {
            Err(ToolError::invalid(format!("direction 只能是 upload 或 download，收到 {other:?}")))
        }
    }
}

/// 上传：内容优先取 `content_base64`，否则读 `local_path`。
async fn upload(
    api: &SessionApi,
    reader: &Args<'_>,
    agent: &str,
    remote_path: &str,
    timeout: u64,
) -> Result<ToolOutcome, ToolError> {
    let limit = reader.optional_u64("max_bytes", 1, u64::MAX)?.unwrap_or(MAX_UPLOAD_BYTES);

    let bytes = if let Some(encoded) = reader.optional_str("content_base64")? {
        BASE64
            .decode(encoded)
            .map_err(|e| ToolError::invalid(format!("content_base64 不是合法 base64：{e}")))?
    } else {
        let local = reader
            .optional_str("local_path")?
            .ok_or_else(|| ToolError::invalid("upload 需要 local_path 或 content_base64"))?;
        tokio::fs::read(local)
            .await
            .map_err(|e| ToolError::invalid(format!("读取 {local} 失败：{e}")))?
    };

    if bytes.len() as u64 > limit {
        return Err(ToolError::invalid(format!(
            "文件 {} 字节，超过上限 {limit} 字节",
            bytes.len()
        )));
    }

    let queued = api
        .call(
            "agent.upload",
            &json!({
                "id": agent,
                "remote_path": remote_path,
                "content": BASE64.encode(&bytes),
            }),
        )
        .await?;

    let task_id = queued.get("task_id").and_then(Value::as_str).unwrap_or_default().to_owned();
    let completed = wait_for_task(api, agent, &task_id, timeout).await;

    Ok(ToolOutcome::text(json!({
        "agent": agent,
        "direction": DIRECTION_UPLOAD,
        "remote_path": remote_path,
        "size_bytes": bytes.len(),
        "task_id": task_id,
        "queued_jobs": queued.get("queued_jobs").cloned().unwrap_or(Value::Null),
        "completed": completed,
    })))
}

/// 下载：等 agent 回传 loot，再落盘或内联。
async fn download(
    api: &SessionApi,
    reader: &Args<'_>,
    agent: &str,
    remote_path: &str,
    timeout: u64,
) -> Result<ToolOutcome, ToolError> {
    let local_path = reader.optional_str("local_path")?.map(str::to_owned);
    let max_bytes =
        reader.optional_u64("max_bytes", 1, u64::MAX)?.unwrap_or(DEFAULT_INLINE_MAX_BYTES);

    let queued =
        api.call("agent.download", &json!({ "id": agent, "remote_path": remote_path })).await?;
    let task_id = queued
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::api("INVALID_TASK_RESPONSE", "下载响应缺少 task_id"))?
        .to_owned();

    let loot = wait_for_download_loot(api, agent, &task_id, timeout).await?;
    let loot_id = loot
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ToolError::api("INVALID_LOOT_RESPONSE", "下载 loot 缺少 id"))?;
    let bytes = api.loot_bytes(loot_id).await?;

    let mut payload = json!({
        "agent": agent,
        "direction": DIRECTION_DOWNLOAD,
        "remote_path": remote_path,
        "task_id": task_id,
        "loot_id": loot_id,
        "size_bytes": bytes.len(),
    });

    if let Some(path) = local_path {
        let target = PathBuf::from(&path);
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    ToolError::invalid(format!("创建目录 {} 失败：{e}", parent.display()))
                })?;
            }
        }
        // 先写 `.part` 再改名，避免中断留下半截文件。
        let temporary = part_path(&target);
        tokio::fs::write(&temporary, &bytes)
            .await
            .map_err(|e| ToolError::invalid(format!("写入 {} 失败：{e}", temporary.display())))?;
        tokio::fs::rename(&temporary, &target)
            .await
            .map_err(|e| ToolError::invalid(format!("重命名 {} 失败：{e}", target.display())))?;
        payload["local_path"] = json!(target.to_string_lossy());
        payload["inline"] = json!(false);
    } else if bytes.len() as u64 <= max_bytes {
        payload["inline"] = json!(true);
        payload["content_base64"] = json!(BASE64.encode(&bytes));
    } else {
        payload["inline"] = json!(false);
        payload["note"] = json!(format!(
            "文件 {} 字节超过内联阈值 {max_bytes}，请传 local_path 落盘",
            bytes.len()
        ));
    }

    Ok(ToolOutcome::text(payload))
}

/// 给落盘路径加 `.part` 后缀。
fn part_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// 等任务至少被 agent 响应过；超时返回 `false`，不当作失败。
async fn wait_for_task(api: &SessionApi, agent: &str, task_id: &str, timeout: u64) -> bool {
    if task_id.is_empty() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let status =
            api.call("agent.task_status", &json!({ "id": agent, "task_id": task_id })).await;
        if let Ok(status) = status {
            let lifecycle = status.get("lifecycle").and_then(Value::as_str).unwrap_or_default();
            if lifecycle == "responses_present" {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// 轮询 loot，按 `task_id` 找下载产物。
async fn wait_for_download_loot(
    api: &SessionApi,
    agent: &str,
    task_id: &str,
    timeout: u64,
) -> Result<Value, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let page = api
            .call("loot.list", &json!({ "kind": "download", "agent_id": agent, "limit": 50 }))
            .await?;
        if let Some(items) = page.get("items").and_then(Value::as_array) {
            if let Some(found) = items
                .iter()
                .find(|item| item.get("task_id").and_then(Value::as_str) == Some(task_id))
            {
                return Ok(found.clone());
            }
        }
        if Instant::now() >= deadline {
            return Err(ToolError::timeout(format!(
                "等待下载 loot 超时（{timeout} 秒）；目标可能仍在传输"
            )));
        }
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}
