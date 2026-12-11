//! SFTP 文件命令：列目录、读、写、建目录、删、重命名。
//!
//! 单独成文件是因为 `remote.rs` 已到行数上限，新命令一律另起小文件；六个命令
//! 同时给 AI 工具层（`core/src/ai/tools/remote_sftp.rs`）与 GUI 通路使用，规则只有一份：
//! 参数校验后直接调 `Core.remote_sftp`（`SftpManager`），不另写第二套协议实现。
//! 工具层已经把 `text` 转成 base64、夹过读长度；这里再权威解码一次并夹一次读长度，
//! 防 GUI 直调漏校验。失败统一经 `sftp::to_tool_error` 映射成 `ToolError::api`，不拼字符串。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use smartlink_core::ai::types::ToolError;
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteSessionId};

use super::super::sftp::{MAX_READ_CHUNK_BYTES, SftpError, clamp_read_len, to_tool_error};
use super::Core;
use super::remote::{opt_bool, opt_u64, req_bool, req_str, req_u64};

/// 会话号从 1 开始，0 保留为「未分配」哨兵；与 `remote.rs` 口径一致。
const MIN_SESSION_ID: u64 = 1;
/// 读 / 写偏移缺省值：从文件开头开始。
const DEFAULT_OFFSET: u64 = 0;
/// 写入缺省不覆盖整文件，只从 `offset` 起覆盖一段。
const DEFAULT_TRUNCATE: bool = false;

/// 统一失败出口：记一条 warn 后转成稳定错误码的 `ToolError`，不向前端 / 模型泄漏连接细节。
fn tool_error(session_id: u64, action: &str, error: &SftpError) -> ToolError {
    tracing::warn!(
        target: REMOTE_LOG_TARGET,
        session_id,
        action,
        %error,
        "SFTP 派发命令失败"
    );
    to_tool_error(error)
}

/// 列出远端目录（强类型直调，零 JSON 参数反射）。
pub(super) async fn sftp_list_typed(
    core: &Core,
    session_id: u64,
    path: &str,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid("参数 `sessionId` 必须是正整数"));
    }
    let id = RemoteSessionId(session_id);
    let entries = core
        .remote_sftp
        .list(id, path)
        .await
        .map_err(|error| tool_error(session_id, "list", &error))?;
    let items: Vec<Value> = entries
        .into_iter()
        .map(|entry| {
            json!({
                "name": entry.name,
                "path": entry.path,
                "isDir": entry.is_dir,
                "size": entry.size,
                // 协议层用 i64 表达「未知」（-1 等），前端与模型只认非负数，故钳到 0。
                "modifiedUnixMs": u64::try_from(entry.modified_unix_ms.max(0)).unwrap_or(0),
            })
        })
        .collect();
    Ok(json!({ "entries": items }))
}

/// 列出远端目录；返回条目数组用 camelCase，字段与前端 `SftpEntry` 一致。
pub(super) async fn sftp_list(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let path = req_str(params, "path")?;
    sftp_list_typed(core, session_id, path).await
}

/// 从 `offset` 起读至多 `len` 字节（强类型直调，零 JSON 参数反射）。
pub(super) async fn sftp_read_typed(
    core: &Core,
    session_id: u64,
    path: &str,
    offset: u64,
    requested_len: u32,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid("参数 `sessionId` 必须是正整数"));
    }
    let len = clamp_read_len(requested_len);
    let id = RemoteSessionId(session_id);
    let (bytes, total) = core
        .remote_sftp
        .read_chunk_meta(id, path, offset, len)
        .await
        .map_err(|error| tool_error(session_id, "read", &error))?;
    let consumed = offset.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    Ok(json!({
        "path": path,
        "offset": offset,
        "bytes": bytes.len(),
        "totalBytes": total,
        "dataBase64": BASE64.encode(&bytes),
        "text": String::from_utf8_lossy(&bytes).into_owned(),
        "truncated": consumed < total,
    }))
}

/// 从 `offset` 起读至多 `len` 字节；同时回 base64 原始字节与文本预览。
///
/// `truncated` 按文件总大小判定：`offset + 本次字节数 < totalBytes` 才为真。
/// 只看「读满没读满」会把正好读到尾部的分片误报成还有剩余。
pub(super) async fn sftp_read(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let path = req_str(params, "path")?;
    let offset = opt_u64(params, "offset")?.unwrap_or(DEFAULT_OFFSET);
    let requested_len = opt_u64(params, "len")?.unwrap_or(u64::from(MAX_READ_CHUNK_BYTES));
    let len_u32 = u32::try_from(requested_len)
        .map_err(|_| ToolError::invalid("参数 `len` 超出 32 位整数范围"))?;
    sftp_read_typed(core, session_id, path, offset, len_u32).await
}

/// 直接按原始字节写入 SFTP 文件片段（零 Base64、零 JSON 反射）。
pub(super) async fn sftp_write_bytes(
    core: &Core,
    session_id: u64,
    path: &str,
    offset: u64,
    truncate: bool,
    data: &[u8],
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid("参数 `sessionId` 必须是正整数"));
    }
    let id = RemoteSessionId(session_id);
    core.remote_sftp
        .write_chunk(id, path, offset, data, truncate)
        .await
        .map_err(|error| tool_error(session_id, "write", &error))?;
    Ok(json!({ "ok": true }))
}

/// 从 `offset` 起写一段；`dataBase64` 是二进制安全入参，这里权威解码一次。
pub(super) async fn sftp_write(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let path = req_str(params, "path")?;
    let offset = opt_u64(params, "offset")?.unwrap_or(DEFAULT_OFFSET);
    let truncate = opt_bool(params, "truncate")?.unwrap_or(DEFAULT_TRUNCATE);
    let data_base64 = req_str(params, "dataBase64")?;
    let data = BASE64
        .decode(data_base64.as_bytes())
        .map_err(|error| ToolError::invalid(format!("`dataBase64` 不是合法 base64：{error}")))?;
    sftp_write_bytes(core, session_id, path, offset, truncate, &data).await
}

/// 新建远端目录（强类型直调）。
pub(super) async fn sftp_mkdir_typed(
    core: &Core,
    session_id: u64,
    path: &str,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid("参数 `sessionId` 必须是正整数"));
    }
    let id = RemoteSessionId(session_id);
    core.remote_sftp
        .mkdir(id, path)
        .await
        .map_err(|error| tool_error(session_id, "mkdir", &error))?;
    Ok(json!({ "ok": true }))
}

/// 新建远端目录。
pub(super) async fn sftp_mkdir(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let path = req_str(params, "path")?;
    sftp_mkdir_typed(core, session_id, path).await
}

/// 删除远端文件或目录（强类型直调）。
pub(super) async fn sftp_remove_typed(
    core: &Core,
    session_id: u64,
    path: &str,
    is_dir: bool,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid("参数 `sessionId` 必须是正整数"));
    }
    let id = RemoteSessionId(session_id);
    core.remote_sftp
        .remove(id, path, is_dir)
        .await
        .map_err(|error| tool_error(session_id, "remove", &error))?;
    Ok(json!({ "ok": true }))
}

/// 删除远端文件或目录；`isDir` 必须与远端类型一致，不让调用方靠猜。
pub(super) async fn sftp_remove(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let path = req_str(params, "path")?;
    let is_dir = req_bool(params, "isDir")?;
    sftp_remove_typed(core, session_id, path, is_dir).await
}

/// 重命名 / 移动远端对象（强类型直调）。
pub(super) async fn sftp_rename_typed(
    core: &Core,
    session_id: u64,
    from: &str,
    to: &str,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid("参数 `sessionId` 必须是正整数"));
    }
    let id = RemoteSessionId(session_id);
    core.remote_sftp
        .rename(id, from, to)
        .await
        .map_err(|error| tool_error(session_id, "rename", &error))?;
    Ok(json!({ "ok": true }))
}

/// 重命名 / 移动远端对象；是否允许覆盖由服务端语义决定。
pub(super) async fn sftp_rename(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let from = req_str(params, "from")?;
    let to = req_str(params, "to")?;
    sftp_rename_typed(core, session_id, from, to).await
}
