//! SFTP 前端命令层：远端目录浏览与 Tauri 2 原生二进制分块读写（零 Base64）。
//!
//! - `remote_sftp_read`：返回 `tauri::ipc::Response::new(bytes)`，前端直收 `ArrayBuffer`；
//! - `remote_sftp_write`：通过 `tauri::ipc::Request` 接收原始二进制体 + 元数据请求头。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use smartlink_app::Core;
use smartlink_app::core::sftp;
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteSessionId};
use tauri::State;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{info, warn};

/// SFTP 文件直传单块字节数（256 KiB），与协议层分块上限对齐。
const SFTP_FILE_TRANSFER_CHUNK_BYTES: usize = 256 * 1024;

/// 下载临时文件单调序号：同进程并发下载同名文件时互不覆盖。
static DOWNLOAD_PART_SEQ: AtomicU64 = AtomicU64::new(1);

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

/// 查询 SFTP 当前默认目录（通常为登录用户主目录，如 `/home/kali` 或 `/root`）。
#[tauri::command]
pub async fn remote_sftp_pwd(
    state: State<'_, Arc<Core>>,
    session_id: u64,
) -> Result<String, String> {
    let dir = state
        .remote_sftp
        .pwd(sftp_session_id(session_id))
        .await
        .map_err(|error| command_error(session_id, "pwd", &error))?;
    info!(target: REMOTE_LOG_TARGET, session_id, path = %dir, "SFTP 解析初始目录完成");
    Ok(dir)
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
        .map_err(|error| command_error(session_id, "mkdir", &error))?;
    info!(target: REMOTE_LOG_TARGET, session_id, path = %path, "SFTP 新建目录完成");
    Ok(())
}

/// 删除文件或目录；`is_dir` 必须与远端对象类型一致（目录非空时自动递归清理）。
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
        .map_err(|error| command_error(session_id, "remove", &error))?;
    info!(target: REMOTE_LOG_TARGET, session_id, path = %path, is_dir, "SFTP 删除完成");
    Ok(())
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
        .map_err(|error| command_error(session_id, "rename", &error))?;
    info!(target: REMOTE_LOG_TARGET, session_id, from = %from, to = %to, "SFTP 重命名完成");
    Ok(())
}

/// 构造下载原子落盘用的同目录临时文件路径，避免跨盘 rename 失败。
fn download_part_path(target: &Path) -> PathBuf {
    sibling_temp_path(target, "part")
}

/// 构造覆盖落盘期间旧目标文件的同目录备份路径，rename 失败时可回滚。
fn download_backup_path(target: &Path) -> PathBuf {
    sibling_temp_path(target, "bak")
}

/// 在目标文件同目录生成带进程与序号标记的隐藏临时文件名。
fn sibling_temp_path(target: &Path, kind: &str) -> PathBuf {
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("download");
    let seq = DOWNLOAD_PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(".{file_name}.smartlink-{kind}-{}-{seq}", std::process::id());
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    }
}

/// 把本地文件直接流式上传到 SFTP 远端路径（零 Base64、文件字节不经过 WebView）。
///
/// 按 256 KiB 分块读取本地文件并写入远端；返回实际写入的字节数。
#[tauri::command]
pub async fn remote_sftp_upload_file(
    app: tauri::AppHandle,
    state: State<'_, Arc<Core>>,
    session_id: u64,
    local_path: String,
    remote_path: String,
) -> Result<u64, String> {
    let remote_trimmed = remote_path.trim();
    if local_path.trim().is_empty() || remote_trimmed.is_empty() {
        return Err("INVALID_ARGS: 本地路径与远端路径不能为空".to_owned());
    }
    let local_resolved =
        crate::local_fs::resolve_allowed_local_file(app, local_path.clone(), true).await?;
    let local_trimmed = local_resolved.to_string_lossy().to_string();
    let metadata = tokio::fs::metadata(&local_resolved)
        .await
        .map_err(|error| format!("IO_ERROR: 无法访问本地文件 {local_trimmed}: {error}"))?;
    if !metadata.is_file() {
        return Err(format!("INVALID_ARGS: {local_trimmed} 不是普通文件，无法上传"));
    }

    let mut file = tokio::fs::File::open(&local_resolved)
        .await
        .map_err(|error| format!("IO_ERROR: 打开本地文件失败: {error}"))?;

    info!(
        target: REMOTE_LOG_TARGET,
        session_id,
        local_path = %local_trimmed,
        remote_path = remote_trimmed,
        size = metadata.len(),
        "SFTP 开始上传本地文件"
    );

    let mut buf = vec![0u8; SFTP_FILE_TRANSFER_CHUNK_BYTES];
    let mut offset: u64 = 0;
    loop {
        let read_len = file
            .read(&mut buf)
            .await
            .map_err(|error| format!("IO_ERROR: 读取本地文件失败: {error}"))?;
        if read_len == 0 {
            if offset == 0 {
                // 空文件也要写一次 truncate=true，保证远端文件被创建或清空。
                state
                    .remote_sftp
                    .write_chunk(sftp_session_id(session_id), remote_trimmed, 0, &[], true)
                    .await
                    .map_err(|error| command_error(session_id, "upload_file", &error))?;
            }
            break;
        }
        state
            .remote_sftp
            .write_chunk(
                sftp_session_id(session_id),
                remote_trimmed,
                offset,
                &buf[..read_len],
                offset == 0,
            )
            .await
            .map_err(|error| command_error(session_id, "upload_file", &error))?;
        offset += read_len as u64;
    }

    info!(
        target: REMOTE_LOG_TARGET,
        session_id,
        local_path = local_trimmed,
        remote_path = remote_trimmed,
        bytes = offset,
        "SFTP 上传本地文件完成"
    );
    Ok(offset)
}

/// 把 SFTP 远端文件直接流式下载到本地路径（零 Base64、临时文件原子落盘）。
///
/// 按 256 KiB 分块读取远端文件并写入同目录临时文件，全部成功后替换目标文件；
/// 途中失败自动清理临时文件，不残留半截脏文件。返回实际下载的字节数。
#[tauri::command]
pub async fn remote_sftp_download_file(
    app: tauri::AppHandle,
    state: State<'_, Arc<Core>>,
    session_id: u64,
    remote_path: String,
    local_path: String,
) -> Result<u64, String> {
    let remote_trimmed = remote_path.trim();
    if remote_trimmed.is_empty() || local_path.trim().is_empty() {
        return Err("INVALID_ARGS: 远端路径与本地路径不能为空".to_owned());
    }
    let target =
        crate::local_fs::resolve_allowed_local_file(app, local_path.clone(), false).await?;
    let local_trimmed = target.to_string_lossy().to_string();
    let part = download_part_path(&target);

    info!(
        target: REMOTE_LOG_TARGET,
        session_id,
        remote_path = remote_trimmed,
        local_path = local_trimmed,
        "SFTP 开始下载远端文件"
    );

    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|error| format!("IO_ERROR: 创建本地临时文件失败: {error}"))?;

    let mut offset: u64 = 0;
    let stream_result: Result<(), String> = async {
        loop {
            let chunk = state
                .remote_sftp
                .read_chunk(
                    sftp_session_id(session_id),
                    remote_trimmed,
                    offset,
                    SFTP_FILE_TRANSFER_CHUNK_BYTES as u32,
                )
                .await
                .map_err(|error| command_error(session_id, "download_file", &error))?;
            if chunk.is_empty() {
                break;
            }
            file.write_all(&chunk)
                .await
                .map_err(|error| format!("IO_ERROR: 写入本地文件失败: {error}"))?;
            offset += chunk.len() as u64;
        }
        file.flush().await.map_err(|error| format!("IO_ERROR: 刷盘失败: {error}"))?;
        Ok(())
    }
    .await;

    drop(file);

    if let Err(error) = stream_result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(error);
    }

    // Windows 下 `tokio::fs::rename` 不能可靠覆盖已存在文件：先把旧目标改名为同目录备份，
    // 新文件 rename 成功后再删备份；任何一步失败都回滚旧文件，避免删除旧文件后新文件落盘失败导致双丢。
    let backup = download_backup_path(&target);
    let had_existing = tokio::fs::try_exists(&target).await.unwrap_or(false);
    if had_existing && let Err(error) = tokio::fs::rename(&target, &backup).await {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(format!("IO_ERROR: 备份已有目标文件失败: {error}"));
    }
    if let Err(error) = tokio::fs::rename(&part, &target).await {
        let _ = tokio::fs::remove_file(&part).await;
        if had_existing {
            let _ = tokio::fs::rename(&backup, &target).await;
        }
        return Err(format!("IO_ERROR: 落盘替换目标文件失败: {error}"));
    }
    if had_existing {
        let _ = tokio::fs::remove_file(&backup).await;
    }

    info!(
        target: REMOTE_LOG_TARGET,
        session_id,
        remote_path = remote_trimmed,
        local_path = %local_trimmed,
        bytes = offset,
        "SFTP 下载远端文件完成"
    );
    Ok(offset)
}
