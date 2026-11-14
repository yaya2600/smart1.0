//! payload 文件域命令：外部导入、删除、构建脚本导出与产物下载。
//!
//! 上游 dispatch 的 `payload.download` 沿用旧会话协议，返回
//! `{ encoding: "base64", data }` 信封而不是二进制流；本层负责在进程内
//! 解信封、落盘，再把最终绝对路径交给前端。这样前端不必再走一次 HTTP
//! 下载，也不会把整个产物在 WebView 里转成字符串。
//!
//! 落盘规则与 `api.rs` 共用 [`crate::api::save_bytes_to_dir`]：文件名清洗、
//! 同名追加序号、目录必须已存在。下载目录优先系统下载目录，取不到时退到
//! 当前目录下的 `downloads/`。

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::{AppHandle, Manager, State};

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：导入外部构建机产出的 Phantom 产物。
const SESSION_PAYLOAD_IMPORT: &str = "payload.import";
/// 会话命令名：删除构建记录与产物。
const SESSION_PAYLOAD_DELETE: &str = "payload.delete";
/// 会话命令名：导出可直接执行的构建脚本。
const SESSION_PAYLOAD_BUILD_SCRIPT: &str = "payload.build_script";
/// 会话命令名：读取产物内容（base64 信封）。
const SESSION_PAYLOAD_DOWNLOAD: &str = "payload.download";

/// 系统下载目录不可用时的兜底子目录名；与 `api.rs` 的同名常量保持一致。
const DOWNLOAD_FALLBACK_DIR: &str = "downloads";

/// 下载信封要求的编码标记；其它编码说明上游协议变了，不能静默当 base64 解。
const ENCODING_BASE64: &str = "base64";

/// 前端没给文件名时的兜底名；`save_bytes_to_dir` 也会再兜一层。
const DEFAULT_DOWNLOAD_NAME: &str = "payload.bin";

/// 导入一份外部构建的产物。
///
/// `name` 可选：空白串由本层丢弃，避免把空名字写进构建记录。
#[tauri::command]
pub async fn payload_import(
    state: State<'_, Arc<Core>>,
    listener: String,
    artifact_base64: String,
    name: Option<String>,
) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(
            SESSION_PAYLOAD_IMPORT,
            import_params(listener, artifact_base64, name),
        ))
        .await
        .map_err(to_command_error)
}

/// 删除一条构建记录；返回 `{ deleted: true }`。
#[tauri::command]
pub async fn payload_delete(state: State<'_, Arc<Core>>, id: String) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_DELETE, id_params(id)))
        .await
        .map_err(to_command_error)
}

/// 导出构建脚本，返回 `{ script, filename }`。
///
/// 脚本含初始化密钥，写盘由前端决定路径（用户主动点「保存」）；
/// 本层只负责把内容取回来，不做落盘。
#[tauri::command]
pub async fn payload_build_script(
    state: State<'_, Arc<Core>>,
    listener: String,
) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_BUILD_SCRIPT, listener_params(listener)))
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

    // 优先系统下载目录；取不到时退回当前目录下的 downloads/。
    let dir = match app.path().download_dir() {
        Ok(dir) => dir,
        Err(_) => std::env::current_dir()
            .map_err(|error| format!("failed to resolve current dir: {error}"))?
            .join(DOWNLOAD_FALLBACK_DIR),
    };
    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    }

    let filename = name
        .map(|raw| raw.trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or_else(|| DEFAULT_DOWNLOAD_NAME.to_owned());
    let target = crate::api::save_bytes_to_dir(&dir, &filename, &bytes)?;
    tracing::info!(
        payload_id = %id,
        size_bytes = bytes.len(),
        path = %target.display(),
        "产物已下载到本地"
    );
    Ok(target.display().to_string())
}

/// 折出 `payload.import` 的参数对象。
fn import_params(
    listener: String,
    artifact_base64: String,
    name: Option<String>,
) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("listener".to_owned(), Value::String(listener));
    // dispatch 侧读 snake_case 的 `artifact_base64`；前端形参是 camelCase。
    params.insert("artifact_base64".to_owned(), Value::String(artifact_base64));
    if let Some(name) = name.map(|raw| raw.trim().to_owned()).filter(|trimmed| !trimmed.is_empty())
    {
        params.insert("name".to_owned(), Value::String(name));
    }
    params
}

/// 折出只有 `id` 一个键的参数对象（下载与删除共用）。
fn id_params(id: String) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("id".to_owned(), Value::String(id));
    params
}

/// 折出只有 `listener` 一个键的参数对象。
fn listener_params(listener: String) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("listener".to_owned(), Value::String(listener));
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 导入参数必须用 dispatch 认识的 snake_case 键；空白名字不能落键。
    #[test]
    fn import_params_drop_blank_name() {
        let params = import_params("edge".to_owned(), "AAAA".to_owned(), Some("  ".to_owned()));
        assert_eq!(params.get("listener").and_then(Value::as_str), Some("edge"));
        assert_eq!(params.get("artifact_base64").and_then(Value::as_str), Some("AAAA"));
        assert!(!params.contains_key("name"));
        assert!(!params.contains_key("artifactBase64"));
    }

    /// 名字两侧空白要去掉，值本身保留。
    #[test]
    fn import_params_trim_name() {
        let params =
            import_params("edge".to_owned(), "AAAA".to_owned(), Some(" phantom ".to_owned()));
        assert_eq!(params.get("name").and_then(Value::as_str), Some("phantom"));
    }

    /// 下载与删除共用同一个 id 参数结构。
    #[test]
    fn id_params_use_single_key() {
        let params = id_params("payload-1".to_owned());
        assert_eq!(params.get("id").and_then(Value::as_str), Some("payload-1"));
        assert_eq!(params.len(), 1);
    }
}
