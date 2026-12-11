//! loot 域命令：抓取结果（截图 / 文件 / 凭据）的列表、原始字节预览与落盘。
//!
//! - `loot_list`：分页 + 类型 / agent 过滤（走 `CoreDispatch`）；
//! - `loot_get_bytes`：直调 `Core::read_loot_bytes` 并以 Tauri 2 `ipc::Response` 返回原始字节（零 Base64）；
//! - `loot_save_to_download` / `loot_save_to_dir`：进程内直读字节落盘，只把绝对路径交给前端。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::{AppHandle, State};

use crate::fs_util::{resolve_download_dir, save_bytes_to_dir};

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：分页列出 loot。
const SESSION_LOOT_LIST: &str = "loot.list";

/// 读取失败的错误码：内容为空或读取异常。
const ERROR_LOOT_READ_FAILED: &str = "LOOT_READ_FAILED";
/// 落盘失败的错误码：目录解析或写文件失败。
const ERROR_LOOT_DOWNLOAD_FAILED: &str = "LOOT_DOWNLOAD_FAILED";

/// 前端没给文件名时的兜底名。
const DEFAULT_SAVE_NAME: &str = "screenshot.bin";

/// 分页列出 loot。
#[tauri::command]
pub async fn loot_list(
    state: State<'_, Arc<Core>>,
    kind: Option<String>,
    agent_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Value, String> {
    let params = list_params(kind, agent_id, limit, offset);
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(session_command(SESSION_LOOT_LIST, params)).await.map_err(to_command_error)
}

/// 读取单条 loot 的原始字节，通过 Tauri 2 `ipc::Response` 直传 `ArrayBuffer`（零 Base64）。
#[tauri::command]
pub async fn loot_get_bytes(
    state: State<'_, Arc<Core>>,
    id: i64,
) -> Result<tauri::ipc::Response, String> {
    let bytes = state.read_loot_bytes(id).await.map_err(to_command_error)?;
    if bytes.is_empty() {
        return Err(format!("{ERROR_LOOT_READ_FAILED}: loot {id} 内容为空"));
    }
    Ok(tauri::ipc::Response::new(bytes))
}

/// 把单条 loot 落盘到系统下载目录，返回最终绝对路径（进程内零 Base64）。
#[tauri::command]
pub async fn loot_save_to_download(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    id: i64,
    filename: Option<String>,
) -> Result<String, String> {
    let bytes = state.read_loot_bytes(id).await.map_err(to_command_error)?;
    if bytes.is_empty() {
        return Err(format!("{ERROR_LOOT_DOWNLOAD_FAILED}: loot {id} 内容为空"));
    }

    let dir = resolve_download_dir(&app)?;
    let name = resolve_save_name(filename);
    let target = save_bytes_to_dir(&dir, &name, &bytes)?;
    tracing::info!(
        loot_id = id,
        size_bytes = bytes.len(),
        path = %target.display(),
        "loot 已保存到本地下载目录"
    );
    Ok(target.display().to_string())
}

/// 把单条 loot 直接落盘到指定本地目录，返回最终绝对路径（Agent 文件下载直落盘，零 Base64）。
#[tauri::command]
pub async fn loot_save_to_dir(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    id: i64,
    dir: String,
    filename: Option<String>,
) -> Result<String, String> {
    let dir_path = crate::local_fs::resolve_allowed_dir(app, dir).await?;
    let bytes = state.read_loot_bytes(id).await.map_err(to_command_error)?;
    let name = resolve_save_name(filename);
    let target = save_bytes_to_dir(&dir_path, &name, &bytes)?;
    tracing::info!(
        loot_id = id,
        size_bytes = bytes.len(),
        path = %target.display(),
        "loot 已保存到指定目录"
    );
    Ok(target.display().to_string())
}

/// 折出 `loot.list` 的参数对象。
///
/// 文本过滤先 trim：空白串视为未指定，不落键。判断放在命令层是因为
/// dispatch 的 `param_opt_str` 只认 `as_str`，空串会被照单全收。
pub(super) fn list_params(
    kind: Option<String>,
    agent_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Map<String, Value> {
    let mut params = Map::new();
    if let Some(kind) = trim_filter(kind) {
        params.insert("kind".to_owned(), Value::String(kind));
    }
    if let Some(agent_id) = trim_filter(agent_id) {
        params.insert("agent_id".to_owned(), Value::String(agent_id));
    }
    if let Some(limit) = limit {
        params.insert("limit".to_owned(), Value::from(limit));
    }
    if let Some(offset) = offset {
        params.insert("offset".to_owned(), Value::from(offset));
    }
    params
}

/// 折出 `id` 参数：用 JSON 数字传递，dispatch 同时接受数字与数字字符串，
/// 这里选更严格的一侧，避免命令层放宽后前端悄悄传错类型。
pub(super) fn id_params(id: i64) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("id".to_owned(), Value::from(id));
    params
}

/// 过滤串归一：trim 后为空返回 `None`，否则返回去掉首尾空白的值。
fn trim_filter(value: Option<String>) -> Option<String> {
    value.map(|raw| raw.trim().to_owned()).filter(|trimmed| !trimmed.is_empty())
}

/// 前端没给名字或只给空白时回落固定名，避免用空字符串做落盘名。
pub(super) fn resolve_save_name(name: Option<String>) -> String {
    name.map(|raw| raw.trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or_else(|| DEFAULT_SAVE_NAME.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 缺省的可选参数不能落键：core 会用默认页大小与 0 偏移。
    #[test]
    fn list_params_skip_absent_optionals() {
        let params = list_params(None, None, None, None);
        assert!(params.is_empty());
    }

    /// 空白过滤串必须当成未指定，否则空串会作为 LIKE 条件把结果收窄成全空。
    #[test]
    fn list_params_drop_blank_filters() {
        let params = list_params(Some("  ".to_owned()), Some("\t".to_owned()), None, None);
        assert!(!params.contains_key("kind"));
        assert!(!params.contains_key("agent_id"));

        let params =
            list_params(Some(" screenshot ".to_owned()), Some("DEADBEEF".to_owned()), None, None);
        assert_eq!(params.get("kind").and_then(Value::as_str), Some("screenshot"));
        // dispatch 侧读 snake_case；camelCase 键名会静默失效。
        assert_eq!(params.get("agent_id").and_then(Value::as_str), Some("DEADBEEF"));
        assert!(!params.contains_key("agentId"));
    }

    /// 分页参数以 JSON 数字落键，不接受字符串。
    #[test]
    fn list_params_keep_paging_as_numbers() {
        let params = list_params(None, None, Some(1), Some(0));
        assert_eq!(params.get("limit").and_then(Value::as_u64), Some(1));
        assert_eq!(params.get("offset").and_then(Value::as_u64), Some(0));
    }

    /// id 走数字类型：数据库主键是 64 位整数，不能被截断成 32 位。
    #[test]
    fn id_params_keep_i64() {
        let params = id_params(4_294_967_296);
        assert_eq!(params.get("id").and_then(Value::as_i64), Some(4_294_967_296));
        assert_eq!(params.len(), 1);
    }

    /// 文件名缺省、空白与两侧空白三种输入都要得到可用的落盘名。
    #[test]
    fn resolve_save_name_falls_back() {
        assert_eq!(resolve_save_name(None), DEFAULT_SAVE_NAME);
        assert_eq!(resolve_save_name(Some("   ".to_owned())), DEFAULT_SAVE_NAME);
        assert_eq!(resolve_save_name(Some(" shot.bmp ".to_owned())), "shot.bmp");
    }
}
