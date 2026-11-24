//! SFTP 前端命令层：远端目录浏览与按偏移读写。
//!
//! 协议实现与状态在 `core/src/remote/sftp.rs`，本层只做两件事：
//! 把 `u64` 会话 id 包成 `RemoteSessionId`、把 base64 与错误码对齐前端契约；
//! 分块上限、路径校验、超时与 SFTP 状态码翻译全部留在协议层。
//!
//! 注意：协议层是**分块**语义，没有整文件读写。`read` 单次最多 256 KiB，
//! `write` 由前端按 offset 逐块送；`truncate=true` 且 `offset=0` 时覆盖整文件。

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use smartlink_app::Core;
use smartlink_app::core::sftp;
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteSessionId};
use tauri::State;
use tracing::warn;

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

/// 按偏移读一段，返回 base64 编码字节；`len` 会被夹到 1..=256 KiB。
#[tauri::command]
pub async fn remote_sftp_read(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    path: String,
    offset: u64,
    len: u32,
) -> Result<String, String> {
    let len = sftp::clamp_read_len(len);
    let bytes = state
        .remote_sftp
        .read_chunk(sftp_session_id(session_id), &path, offset, len)
        .await
        .map_err(|error| command_error(session_id, "read", &error))?;
    Ok(BASE64.encode(bytes))
}

/// 按偏移写一段；`truncate=true` 且 `offset=0` 表示整文件覆盖。
///
/// 先解码一次 base64：形状错误在命令层就拒掉，避免把脏数据送进协议层。
/// 单块超过 256 KiB 由协议层判 `TooLarge`，本层不重复一份上限判定。
#[tauri::command]
pub async fn remote_sftp_write(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    path: String,
    offset: u64,
    data_base64: String,
    truncate: bool,
) -> Result<(), String> {
    let data = BASE64
        .decode(data_base64.as_bytes())
        .map_err(|error| format!("INVALID_ARGS: dataBase64 不是合法 base64：{error}"))?;
    state
        .remote_sftp
        .write_chunk(sftp_session_id(session_id), &path, offset, &data, truncate)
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
