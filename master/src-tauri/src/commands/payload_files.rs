//! payload 文件域命令：构建记录删除与产物下载。
//!
//! 删除直调 `Core::payload_delete` 强类型方法；下载直接调用
//! `Core::read_payload_bytes` 读取磁盘/库内原始字节并落盘，
//! 进程内零 Base64 编解码，前端只收最终落盘绝对路径。
//!
//! 下载目录解析、文件名清洗、同名追加序号统一由 [`crate::fs_util`] 提供：
//! 优先系统下载目录，取不到时退到当前目录下的 `downloads/`。

use std::sync::Arc;

use serde_json::Value;
use smartlink_app::Core;
use tauri::{AppHandle, State};

use crate::fs_util::{resolve_download_dir, save_bytes_to_dir};

use super::to_command_error;

/// 回包序列化失败的错误码，与 app 派发层口径一致。
const SERIALIZE_FAILED_CODE: &str = "SERIALIZE_FAILED";

/// 前端没给文件名时的兜底名；`save_bytes_to_dir` 也会再兜一层。
const DEFAULT_DOWNLOAD_NAME: &str = "payload.bin";

/// 删除一条构建记录；返回 `{ deleted: true }`。
#[tauri::command]
pub async fn payload_delete(state: State<'_, Arc<Core>>, id: String) -> Result<Value, String> {
    let deleted = state.payload_delete(&id).await.map_err(to_command_error)?;
    serde_json::to_value(deleted)
        .map_err(|error| format!("{SERIALIZE_FAILED_CODE}: 序列化 payload 回包失败：{error}"))
}

/// 下载产物：进程内直读原始字节 → 落盘 → 返回绝对路径（零 Base64）。
#[tauri::command]
pub async fn payload_download(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    id: String,
    name: Option<String>,
) -> Result<String, String> {
    let bytes = state.read_payload_bytes(&id).await.map_err(to_command_error)?;
    if bytes.is_empty() {
        return Err("PAYLOAD_DOWNLOAD_FAILED: 产物内容为空".to_owned());
    }

    // 目录解析与创建统一在 fs_util，避免与构建脚本导出给出不同答案。
    let dir = resolve_download_dir(&app)?;
    let filename = resolve_download_name(name);
    let target = save_bytes_to_dir(&dir, &filename, &bytes)?;
    tracing::info!(
        payload_id = %id,
        size_bytes = bytes.len(),
        path = %target.display(),
        "产物已下载到本地"
    );
    Ok(target.display().to_string())
}

/// 前端没给名字或只给空白时回落固定名，避免用空字符串做落盘名。
fn resolve_download_name(name: Option<String>) -> String {
    name.map(|raw| raw.trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or_else(|| DEFAULT_DOWNLOAD_NAME.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空名字与纯空白都要回落到固定名，否则会写出没有扩展名的空文件名。
    #[test]
    fn resolve_download_name_falls_back() {
        assert_eq!(resolve_download_name(None), DEFAULT_DOWNLOAD_NAME);
        assert_eq!(resolve_download_name(Some("   ".to_owned())), DEFAULT_DOWNLOAD_NAME);
        assert_eq!(resolve_download_name(Some(" a.bin ".to_owned())), "a.bin");
    }
}
