//! SFTP 前端命令层：远端目录浏览与 Tauri 2 原生二进制分块读写（零 Base64）。
//!
//! - `remote_sftp_read`：返回 `tauri::ipc::Response::new(bytes)`，前端直收 `ArrayBuffer`；
//! - `remote_sftp_write`：通过 `tauri::ipc::Request` 接收原始二进制体 + 元数据请求头。

use std::sync::Arc;

use serde::Serialize;
use smartlink_app::Core;
use smartlink_app::core::sftp;
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteSessionId};
use tauri::State;
use tracing::warn;

/// 写入命令请求头：会话号（十进制 u64）。
const HEADER_SESSION_ID: &str = "x-session-id";
/// 写入命令请求头：远端绝对路径（UTF-8 百分号编码，确保中文路径安全通过 HTTP Header）。
const HEADER_PATH: &str = "x-path";
/// 写入命令请求头：写入起始偏移（十进制 u64）。
const HEADER_OFFSET: &str = "x-offset";
/// 写入命令请求头：是否截断（`"1"` / `"true"` 为截断）。
const HEADER_TRUNCATE: &str = "x-truncate";

/// 目录项视图；字段名与前端 `SftpEntry` 的 camelCase 一一对应。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpEntry {
    /// 文件名（不含路径）。
    pub name: String,
    /// 远端绝对路径。
    pub path: String,
    /// true=目录，false=普通文件。
    pub is_dir: bool,
    /// 文件字节数；目录通常为 0。
    pub size: u64,
    /// 修改时刻（Unix 毫秒）；对端未提供时为 0。
    ///
    /// 协议层用 `i64` 表达「未知」（-1 等），前端只认非负数，故这里钳到 0。
    pub modified_unix_ms: u64,
}

/// 把前端数字会话 id 包成协议层类型；不做存在性校验，交给 `SftpManager`。
fn sftp_session_id(raw: u64) -> RemoteSessionId {
    RemoteSessionId(raw)
}

/// 统一失败出口：记一条 warn 再返回带前缀码的中文错误。
///
/// 每条命令失败都走这里，保证日志字段（session_id / action）口径一致，
/// 且错误码映射只有 `smartlink_app::core::sftp` 一份。
fn command_error(session_id: u64, action: &str, error: &sftp::SftpError) -> String {
    warn!(target: REMOTE_LOG_TARGET, session_id, action, %error, "SFTP 命令失败");
    sftp::to_command_error(error)
}

/// 列目录：`path` 为远端绝对路径。
#[tauri::command]
pub async fn remote_sftp_list(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    path: String,
) -> Result<Vec<SftpEntry>, String> {
    let entries = state
        .remote_sftp
        .list(sftp_session_id(session_id), &path)
        .await
        .map_err(|error| command_error(session_id, "list", &error))?;
    Ok(entries
        .into_iter()
        .map(|entry| SftpEntry {
            name: entry.name,
            path: entry.path,
            is_dir: entry.is_dir,
            size: entry.size,
            modified_unix_ms: entry.modified_unix_ms.max(0) as u64,
        })
        .collect())
}

/// 按偏移读一段，通过 Tauri 2 `ipc::Response` 直传原始字节（零 Base64）；`len` 夹到 1..=256 KiB。
#[tauri::command]
pub async fn remote_sftp_read(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    path: String,
    offset: u64,
    len: u32,
) -> Result<tauri::ipc::Response, String> {
    let len = sftp::clamp_read_len(len);
    let bytes = state
        .remote_sftp
        .read_chunk(sftp_session_id(session_id), &path, offset, len)
        .await
        .map_err(|error| command_error(session_id, "read", &error))?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// 按偏移写一段原始二进制字节（Tauri 2 `ipc::Request` 原始体，零 Base64）。
///
/// 元数据经 `x-session-id` / `x-path`（百分号编码）/ `x-offset` / `x-truncate` 请求头传入；
/// 请求体为空切片且 `truncate=true` 时表示截断清空远端文件。
#[tauri::command]
pub async fn remote_sftp_write(
    state: State<'_, Arc<Core>>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let headers = request.headers();
    let session_id = super::parse_header_u64(headers, HEADER_SESSION_ID)?;
    let raw_path = super::required_header_str(headers, HEADER_PATH)?;
    let path = super::percent_decode_utf8(raw_path)?;
    let offset = super::parse_header_u64(headers, HEADER_OFFSET)?;
    let truncate =
        matches!(super::required_header_str(headers, HEADER_TRUNCATE)?, "1" | "true" | "TRUE");

    let data: &[u8] = match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => bytes.as_slice(),
        tauri::ipc::InvokeBody::Json(_) => {
            return Err("INVALID_ARGS: SFTP 写入只接受原始二进制请求体".to_owned());
        }
    };

    state
        .remote_sftp
        .write_chunk(sftp_session_id(session_id), &path, offset, data, truncate)
        .await
        .map_err(|error| command_error(session_id, "write", &error))
}

/// 新建目录。
#[tauri::command]
pub async fn remote_sftp_mkdir(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    path: String,
) -> Result<(), String> {
    state
        .remote_sftp
        .mkdir(sftp_session_id(session_id), &path)
        .await
        .map_err(|error| command_error(session_id, "mkdir", &error))
}

/// 删除文件或目录；`is_dir` 必须与远端对象类型一致。
#[tauri::command]
pub async fn remote_sftp_remove(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    path: String,
    is_dir: bool,
) -> Result<(), String> {
    state
        .remote_sftp
        .remove(sftp_session_id(session_id), &path, is_dir)
        .await
        .map_err(|error| command_error(session_id, "remove", &error))
}

/// 重命名 / 移动；`from` / `to` 都是远端绝对路径。
#[tauri::command]
pub async fn remote_sftp_rename(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    from: String,
    to: String,
) -> Result<(), String> {
    state
        .remote_sftp
        .rename(sftp_session_id(session_id), &from, &to)
        .await
        .map_err(|error| command_error(session_id, "rename", &error))
}
