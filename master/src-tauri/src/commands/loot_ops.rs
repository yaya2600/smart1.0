//! loot 批量操作与排序查询：删除、批量另存、按抓取时间排序的分页列表。
//!
//! 三个命令都直调 `Core` 的强类型服务（`loot_delete` / `loot_query_ordered` /
//! `loot_save_many_to_download`），不再经过字符串路由与 JSON 参数拼装。

use std::sync::Arc;

use serde_json::{Value, json};
use smartlink_app::Core;
use tauri::{AppHandle, State};

use crate::fs_util::resolve_download_dir;

use super::loot::{serialize_result, trim_filter};
use super::to_command_error;

/// 删除单条抓取记录（库记录 + 产物目录内的落盘文件）。
#[tauri::command]
pub async fn loot_delete(state: State<'_, Arc<Core>>, id: i64) -> Result<Value, String> {
    let result = state.loot_delete(id).await.map_err(to_command_error)?;
    serialize_result(&result)
}

/// 按指定排序口径分页列出 loot。
///
/// 过滤参数与 `loot_list` 完全一致；`order` 留空时由强类型服务回落到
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
    // 与旧分发顺序一致：先校验排序参数，再解析过滤条件。
    let order = Core::parse_loot_order(order.as_deref()).map_err(to_command_error)?;
    let kind = trim_filter(kind);
    let agent_id = trim_filter(agent_id);
    let filter =
        Core::loot_list_filter(kind.as_deref(), agent_id.as_deref()).map_err(to_command_error)?;
    let page =
        state.loot_query_ordered(&filter, order, limit, offset).await.map_err(to_command_error)?;
    serialize_result(&page)
}

/// 批量把选中的 loot 落盘到系统下载目录。
///
/// 空选择直接回空结果：既不去解析下载目录，也不进入落盘循环，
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
    let result = state.loot_save_many_to_download(&ids, names.as_deref(), &dir).await;
    tracing::info!(saved = result.saved.len(), failed = result.failed.len(), "loot 批量另存结束");
    serialize_result(&result)
}

#[cfg(test)]
mod tests {
    use smartlink_core::database::LootOrder;

    use super::*;

    /// 排序串 trim 后解析；空白串与缺省都回落默认口径。
    #[test]
    fn parse_loot_order_trims_and_defaults_blank() {
        assert_eq!(
            Core::parse_loot_order(Some(" captured_desc ")).unwrap(),
            LootOrder::CapturedAtDesc
        );
        assert_eq!(Core::parse_loot_order(Some("   ")).unwrap(), LootOrder::IdDesc);
        assert_eq!(Core::parse_loot_order(None).unwrap(), LootOrder::IdDesc);
    }

    /// 非法排序串回显输入并报参数错误。
    #[test]
    fn parse_loot_order_rejects_unknown_token() {
        let error = Core::parse_loot_order(Some("captured")).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("captured"));
    }

    /// 过滤与分页参数在强类型入口与列表命令同口径，不会因排序入口丢掉过滤。
    #[test]
    fn query_filter_reuses_loot_list_filter_shape() {
        let filter = Core::loot_list_filter(Some("screenshot"), Some("0000002A")).unwrap();
        assert_eq!(filter.kind_contains.as_deref(), Some("screenshot"));
        assert_eq!(filter.agent_id, Some(0x2A));
    }
}
