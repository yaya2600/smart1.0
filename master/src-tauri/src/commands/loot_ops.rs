//! loot 批量操作与排序查询：删除、批量另存、按抓取时间排序的分页列表。
//!
//! 三个命令都折成会话命令交给 `CoreDispatch`，本层不碰数据库：
//! - `loot_delete` → `loot.delete`
//! - `loot_query_ordered` → `loot.query`（`loot.list` 的字段 + `order`）
//! - `loot_save_many_to_download` → 逐条 `loot.show` 后在本进程解码落盘
//!
//! 批量另存刻意不整体失败：一条坏记录（内容为空、路径被占用）不应让
//! 用户已经选中的其余条目白跑一趟，回包用 `saved` / `failed` 两张表分开报。

use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::CoreDispatch;
use tauri::{AppHandle, State};

use crate::fs_util::{resolve_download_dir, save_bytes_to_dir};

use super::loot::{SESSION_LOOT_SHOW, id_params, list_params, read_base64, resolve_save_name};
use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：删除单条 loot。
const SESSION_LOOT_DELETE: &str = "loot.delete";
/// 会话命令名：带排序的分页查询。
const SESSION_LOOT_QUERY: &str = "loot.query";

/// 批量另存读取正文失败时的错误码前缀。
const ERROR_LOOT_READ_FAILED: &str = "LOOT_READ_FAILED";
/// 批量另存解码或落盘失败时的错误码前缀。
const ERROR_LOOT_SAVE_FAILED: &str = "LOOT_DOWNLOAD_FAILED";

/// 删除单条抓取记录（库记录 + 产物目录内的落盘文件）。
#[tauri::command]
pub async fn loot_delete(state: State<'_, Arc<Core>>, id: i64) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_LOOT_DELETE, id_params(id)))
        .await
        .map_err(to_command_error)
}

/// 按指定排序口径分页列出 loot。
///
/// 过滤参数与 `loot_list` 完全一致；`order` 留空时由 dispatch 侧回落到
/// 主键倒序，前端下拉框「默认」项可以直接传 `None`。
#[tauri::command]
pub async fn loot_query_ordered(
    state: State<'_, Arc<Core>>,
    kind: Option<String>,
    agent_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
    order: Option<String>,
) -> Result<Value, String> {
    let params = ordered_params(kind, agent_id, limit, offset, order);
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(session_command(SESSION_LOOT_QUERY, params)).await.map_err(to_command_error)
}

/// 批量把选中的 loot 落盘到系统下载目录。
///
/// 空选择直接回空结果：既不去解析下载目录，也不构造分发器，
/// 保证「没选任何东西」不会因为目录不可写而报错。
/// `names` 与 `ids` 按下标对齐；越界或缺失的位置回落到默认文件名。
#[tauri::command]
pub async fn loot_save_many_to_download(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    ids: Vec<i64>,
    names: Option<Vec<String>>,
) -> Result<Value, String> {
    if ids.is_empty() {
        return Ok(json!({ "saved": [], "failed": [] }));
    }

    let dir = resolve_download_dir(&app)?;
    let dispatch = dispatcher(state.inner());
    let mut saved = Vec::with_capacity(ids.len());
    let mut failed = Vec::new();

    for (index, id) in ids.iter().copied().enumerate() {
        let name = name_at(names.as_deref(), index);
        match save_one(&dispatch, &dir, id, name).await {
            Ok(path) => saved.push(json!({ "id": id, "path": path })),
            // 失败项保留原始中文错误，前端直接进 Toast 的 warn 文案。
            Err(error) => failed.push(json!({ "id": id, "error": error })),
        }
    }

    tracing::info!(saved = saved.len(), failed = failed.len(), "loot 批量另存结束");
    Ok(json!({ "saved": saved, "failed": failed }))
}

/// 折出 `loot.query` 的参数对象：过滤 + 分页沿用列表口径，再补排序。
fn ordered_params(
    kind: Option<String>,
    agent_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
    order: Option<String>,
) -> Map<String, Value> {
    let mut params = list_params(kind, agent_id, limit, offset);
    // 空白排序串视为未指定，交给 dispatch 用默认口径；非法值由 dispatch 报错。
    if let Some(order) = order.map(|raw| raw.trim().to_owned()).filter(|value| !value.is_empty()) {
        params.insert("order".to_owned(), Value::String(order));
    }
    params
}

/// 按下标取文件名：缺失、越界都回 `None`，由落盘逻辑用默认名兜底。
fn name_at(names: Option<&[String]>, index: usize) -> Option<String> {
    names.and_then(|list| list.get(index)).cloned()
}

/// 单条另存：取 base64 信封 → 解码 → 写入下载目录，返回最终绝对路径。
async fn save_one(
    dispatch: &Arc<dyn CoreDispatch>,
    dir: &Path,
    id: i64,
    name: Option<String>,
) -> Result<String, String> {
    let envelope = dispatch
        .dispatch(session_command(SESSION_LOOT_SHOW, id_params(id)))
        .await
        .map_err(to_command_error)?;
    let label = format!("loot {id}");
    let encoded = read_base64(&envelope, ERROR_LOOT_READ_FAILED, &label)?;
    let bytes = BASE64
        .decode(encoded.as_str())
        .map_err(|error| format!("{ERROR_LOOT_SAVE_FAILED}: {label} base64 解码失败：{error}"))?;
    if bytes.is_empty() {
        return Err(format!("{ERROR_LOOT_SAVE_FAILED}: {label} 内容为空"));
    }

    let target = save_bytes_to_dir(dir, &resolve_save_name(name), &bytes)?;
    tracing::info!(loot_id = id, size_bytes = bytes.len(), path = %target.display(), "loot 已保存到本地");
    Ok(target.display().to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{name_at, ordered_params};

    /// 排序串 trim 后落键；空白串不落键，保持默认口径。
    #[test]
    fn ordered_params_keeps_only_meaningful_order() {
        let params = ordered_params(None, None, None, None, Some(" captured_desc ".to_owned()));
        assert_eq!(params.get("order").and_then(Value::as_str), Some("captured_desc"));

        let blank = ordered_params(None, None, None, None, Some("   ".to_owned()));
        assert!(!blank.contains_key("order"));

        let absent = ordered_params(None, None, None, None, None);
        assert!(absent.is_empty());
    }

    /// 过滤与分页字段必须与 `loot.list` 同形，不能因为加了排序就丢掉。
    #[test]
    fn ordered_params_reuses_list_shape() {
        let params = ordered_params(
            Some(" screenshot ".to_owned()),
            Some("0000002A".to_owned()),
            Some(20),
            Some(40),
            Some("captured_asc".to_owned()),
        );
        assert_eq!(params.get("kind").and_then(Value::as_str), Some("screenshot"));
        assert_eq!(params.get("agent_id").and_then(Value::as_str), Some("0000002A"));
        assert_eq!(params.get("limit").and_then(Value::as_u64), Some(20));
        assert_eq!(params.get("offset").and_then(Value::as_u64), Some(40));
        assert_eq!(params.get("order").and_then(Value::as_str), Some("captured_asc"));
    }

    /// 文件名按选择顺序对齐；越界或整组缺失都回 None。
    #[test]
    fn name_at_aligns_with_selection_order() {
        let names = vec!["a.bin".to_owned(), "b.bin".to_owned()];
        assert_eq!(name_at(Some(&names), 0).as_deref(), Some("a.bin"));
        assert_eq!(name_at(Some(&names), 1).as_deref(), Some("b.bin"));
        assert!(name_at(Some(&names), 2).is_none());
        assert!(name_at(None, 0).is_none());
    }
}
