//! loot 域命令：抓取结果（截图 / 文件 / 凭据）的列表、原始字节预览与落盘。
//!
//! - `loot_list`：分页 + 类型 / agent 过滤，直调 `Core::loot_list` 强类型服务；
//! - `loot_get_bytes`：直调 `Core::loot_get_bytes` 并以 Tauri 2 `ipc::Response` 返回原始字节（零 Base64）；
//! - `loot_save_to_download` / `loot_save_to_dir`：直调 `Core` 落盘方法，只把绝对路径交给前端。

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use smartlink_app::Core;
use tauri::{AppHandle, State};

use crate::fs_util::resolve_download_dir;

use super::to_command_error;

/// 读取失败的错误码：内容为空或读取异常。
const ERROR_LOOT_READ_FAILED: &str = "LOOT_READ_FAILED";

/// 分页列出 loot。
#[tauri::command]
pub async fn loot_list(
    state: State<'_, Arc<Core>>,
    kind: Option<String>,
    agent_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Value, String> {
    let kind = trim_filter(kind);
    let agent_id = trim_filter(agent_id);
    let filter =
        Core::loot_list_filter(kind.as_deref(), agent_id.as_deref()).map_err(to_command_error)?;
    let page = state.loot_list(&filter, limit, offset).await.map_err(to_command_error)?;
    serialize_result(&page)
}

/// 读取单条 loot 的原始字节，通过 Tauri 2 `ipc::Response` 直传 `ArrayBuffer`（零 Base64）。
#[tauri::command]
pub async fn loot_get_bytes(
    state: State<'_, Arc<Core>>,
    id: i64,
) -> Result<tauri::ipc::Response, String> {
    let bytes = state.loot_get_bytes(id).await.map_err(to_command_error)?;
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
    let dir = resolve_download_dir(&app)?;
    let target = state
        .loot_save_to_download(id, &dir, filename.as_deref())
        .await
        .map_err(|error| error.to_string())?;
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
    let target = state
        .loot_save_to_dir(id, &dir_path, filename.as_deref())
        .await
        .map_err(|error| error.to_string())?;
    Ok(target.display().to_string())
}

/// 过滤串归一：trim 后为空返回 `None`，否则返回去掉首尾空白的值。
pub(super) fn trim_filter(value: Option<String>) -> Option<String> {
    value.map(|raw| raw.trim().to_owned()).filter(|trimmed| !trimmed.is_empty())
}

/// 把强类型服务结果序列化成前端可读的 JSON；失败只会来自结构实现错误。
pub(super) fn serialize_result<T: Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| format!("SERIALIZE_FAILED: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空白过滤串必须当成未指定，否则空串会作为 LIKE 条件把结果收窄成全空。
    #[test]
    fn trim_filter_drops_blank_and_trims_surrounding_space() {
        assert_eq!(trim_filter(None), None);
        assert_eq!(trim_filter(Some("  ".to_owned())), None);
        assert_eq!(trim_filter(Some("\t".to_owned())), None);
        assert_eq!(trim_filter(Some(" screenshot ".to_owned())).as_deref(), Some("screenshot"));
        assert_eq!(trim_filter(Some("DEADBEEF".to_owned())).as_deref(), Some("DEADBEEF"));
    }

    /// 强类型过滤构造接受十六进制 agent 编号并拒绝非法值。
    #[test]
    fn loot_list_filter_parses_agent_id_and_reports_error() {
        let filter = Core::loot_list_filter(Some("screenshot"), Some("DEADBEEF")).unwrap();
        assert_eq!(filter.kind_contains.as_deref(), Some("screenshot"));
        assert_eq!(filter.agent_id, Some(0xDEAD_BEEF));

        let error = Core::loot_list_filter(None, Some("nope")).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
    }
}
