//! 抓取结果的删除与可排序分页查询。
//!
//! `loot.list` 固定按主键倒序；界面还需要两种能力：
//! 1. `loot.delete`：删数据库记录，并顺带清掉落在产物目录里的落盘文件；
//! 2. `loot.query`：在完全相同的过滤条件上叠加排序口径（入库时间 / 抓取时间）。
//!
//! 删除只清理 `<数据库目录>/loot` 内的文件；记录里的存储路径若指向别处
//! （手工导入、旧版本迁移），只删库不删盘，避免误删用户文件。

use std::path::Path;

use serde_json::{Value, json};
use smartlink_core::ai::types::ToolError;
use smartlink_core::database::LootOrder;
use smartlink_core::database::loot_ops::query_ordered;

use super::{Core, loot};

/// 排序参数缺省值：与 `loot.list` 的历史口径一致（最新入库在前）。
const DEFAULT_ORDER_TOKEN: &str = "id_desc";

/// 排序参数不认识时的提示文案里列出的合法取值。
const ORDER_TOKENS_HINT: &str = "id_desc / captured_desc / captured_asc";

/// `loot.delete` / `loot.query` 的分发入口；命令名不匹配时返回 `None`。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "loot.delete" => delete(core, params).await,
        "loot.query" => query(core, params).await,
        _ => return None,
    };
    Some(out)
}

/// 解析排序参数；缺省走主键倒序，无法识别时报参数错误。
fn resolve_order(params: &Value) -> Result<LootOrder, ToolError> {
    let raw = params.get("order").and_then(Value::as_str).unwrap_or(DEFAULT_ORDER_TOKEN);
    LootOrder::parse(raw).ok_or_else(|| {
        // 回显原始输入便于定位，但不能把它拼进 SQL：排序片段只来自常量表。
        ToolError::invalid(format!("`order` 只接受 {ORDER_TOKENS_HINT}，收到 `{raw}`"))
    })
}

/// 把排序口径折回前端使用的规范字符串，供回包原样带回。
fn order_token(order: LootOrder) -> &'static str {
    match order {
        LootOrder::IdDesc => "id_desc",
        LootOrder::CapturedAtDesc => "captured_desc",
        LootOrder::CapturedAtAsc => "captured_asc",
    }
}

/// 删除一条抓取记录。
///
/// 先 `get` 拿存储路径再删行：行删掉之后路径就取不到了。
/// 记录不存在时返回 `NOT_FOUND`，与 `loot.show` 的判定口径一致。
async fn delete(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let id = loot::parse_loot_id(params)?;
    let repository = core.db.loot();

    let record = repository
        .get(id)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("读取 loot {id} 失败：{error}")))?
        .ok_or_else(|| ToolError::not_found(format!("loot {id} 不存在")))?;

    repository
        .delete(id)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("删除 loot {id} 失败：{error}")))?;

    // 落盘文件清理是附赠动作：失败只告警，不回滚已经成功的删库。
    remove_storage_file(core, record.storage_path.as_deref()).await;

    tracing::info!(loot_id = id, "抓取记录已删除");
    Ok(json!({ "deleted": true, "id": id }))
}

/// 清理落盘产物：只删产物目录内的路径，任何失败都不影响删除结果。
async fn remove_storage_file(core: &Core, storage_path: Option<&str>) {
    let Some(raw) = storage_path else {
        return;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }

    let path = Path::new(trimmed);
    if !path.starts_with(core.db.loot_dir()) {
        // 路径可能来自旧版本或手工导入，宁可留下孤儿文件也不误删。
        tracing::warn!(path = trimmed, "存储路径不在抓取产物目录内，仅删除数据库记录");
        return;
    }

    match tokio::fs::remove_file(path).await {
        Ok(()) => tracing::info!(path = trimmed, "已删除抓取产物文件"),
        // 文件早已被清理是常态，不当作错误刷日志。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!(path = trimmed, %error, "删除抓取产物文件失败"),
    }
}

/// 按指定排序口径分页查询抓取结果。
///
/// 回包形状在 `loot.list` 的基础上多一个 `order` 字段，其余字段逐项对齐，
/// 前端可以复用同一套解析逻辑。
async fn query(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let order = resolve_order(params)?;
    let filter = loot::build_loot_filter(params)?;
    let (limit, offset) = loot::page_window(params);

    let total = core
        .db
        .loot()
        .count_filtered(&filter)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("统计 loot 失败：{error}")))?;
    let records =
        query_ordered(core.db.pool(), &filter, order, i64::from(limit), i64::from(offset))
            .await
            .map_err(|error| ToolError::api("DB_ERROR", format!("查询 loot 失败：{error}")))?;

    let items: Vec<Value> = records.iter().map(loot::summarize).collect();
    Ok(json!({
        "total": total,
        "limit": limit,
        "offset": offset,
        "order": order_token(order),
        "items": items,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{DEFAULT_ORDER_TOKEN, LootOrder, order_token, resolve_order};

    /// 缺省、显式取值与大小写容错：解析结果必须与常量表一一对应。
    #[test]
    fn resolve_order_defaults_and_accepts_known_tokens() {
        assert_eq!(resolve_order(&json!({})).unwrap(), LootOrder::IdDesc);
        assert_eq!(
            resolve_order(&json!({ "order": "captured_desc" })).unwrap(),
            LootOrder::CapturedAtDesc
        );
        assert_eq!(
            resolve_order(&json!({ "order": " CAPTURED_ASC " })).unwrap(),
            LootOrder::CapturedAtAsc
        );
        assert_eq!(DEFAULT_ORDER_TOKEN, "id_desc");
    }

    /// 未知取值（含类型不符）一律报 INVALID_ARGS，并回显原始输入。
    #[test]
    fn resolve_order_rejects_unknown_tokens() {
        let error = resolve_order(&json!({ "order": "captured" })).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("captured"));

        // 数字不是合法排序参数：缺省分支只认字符串，因此这里走默认值而不是报错。
        assert_eq!(resolve_order(&json!({ "order": 7 })).unwrap(), LootOrder::IdDesc);
    }

    /// 回包里的 `order` 必须是前端可回传的规范 token，与解析入口闭环。
    #[test]
    fn order_token_round_trips_through_parse() {
        for token in ["id_desc", "captured_desc", "captured_asc"] {
            let parsed = LootOrder::parse(token).expect("token must parse");
            assert_eq!(order_token(parsed), token);
        }
    }
}
