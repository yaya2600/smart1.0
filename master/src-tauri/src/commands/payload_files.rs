//! payload 文件域命令：构建记录删除与产物下载。
//!
//! 上游 dispatch 的 `payload.download` 沿用旧会话协议，返回
//! `{ encoding: "base64", data }` 信封而不是二进制流；本层负责在进程内
//! 解信封、落盘，再把最终绝对路径交给前端。这样前端不必再走一次 HTTP
//! 下载，也不会把整个产物在 WebView 里转成字符串。
//!
//! 下载目录解析、文件名清洗、同名追加序号统一由 [`crate::fs_util`] 提供：
//! 优先系统下载目录，取不到时退到当前目录下的 `downloads/`。

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::{AppHandle, State};

use crate::fs_util::{resolve_download_dir, save_bytes_to_dir};

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：删除构建记录与产物。
const SESSION_PAYLOAD_DELETE: &str = "payload.delete";
/// 会话命令名：读取产物内容（base64 信封）。
const SESSION_PAYLOAD_DOWNLOAD: &str = "payload.download";

/// 下载信封要求的编码标记；其它编码说明上游协议变了，不能静默当 base64 解。
const ENCODING_BASE64: &str = "base64";

/// 前端没给文件名时的兜底名；`save_bytes_to_dir` 也会再兜一层。
const DEFAULT_DOWNLOAD_NAME: &str = "payload.bin";

/// 删除一条构建记录；返回 `{ deleted: true }`。
#[tauri::command]
pub async fn payload_delete(state: State<'_, Arc<Core>>, id: String) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_DELETE, id_params(id)))
        .await
        .map_err(to_command_error)
}

/// 下载产物：解 base64 信封 → 落盘 → 返回绝对路径。
///
/// 失败分支统一用 `PAYLOAD_DOWNLOAD_FAILED`：信封缺字段、编码不是 base64、
/// 解码失败都属于「上游给的东西不可用」，前端只需要一个可显示的错误。
#[tauri::command]
pub async fn payload_download(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    id: String,
    name: Option<String>,
) -> Result<String, String> {
    let dispatch = dispatcher(state.inner());
    let envelope = dispatch
        .dispatch(session_command(SESSION_PAYLOAD_DOWNLOAD, id_params(id.clone())))
        .await
        .map_err(to_command_error)?;

    let encoding = envelope.get("encoding").and_then(Value::as_str);
    if encoding != Some(ENCODING_BASE64) {
        return Err(format!(
            "PAYLOAD_DOWNLOAD_FAILED: 产物信封编码不是 {ENCODING_BASE64}（收到 {encoding:?}）"
        ));
    }
    let encoded = envelope
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| "PAYLOAD_DOWNLOAD_FAILED: 产物信封缺少 data 字段".to_owned())?;
    let bytes = BASE64
        .decode(encoded)
        .map_err(|error| format!("PAYLOAD_DOWNLOAD_FAILED: 产物 base64 解码失败：{error}"))?;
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

/// 折出只有 `id` 一个键的参数对象（下载与删除共用）。
fn id_params(id: String) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("id".to_owned(), Value::String(id));
    params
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

    /// 下载与删除共用同一个 id 参数结构。
    #[test]
    fn id_params_use_single_key() {
        let params = id_params("payload-1".to_owned());
        assert_eq!(params.get("id").and_then(Value::as_str), Some("payload-1"));
        assert_eq!(params.len(), 1);
    }
}
