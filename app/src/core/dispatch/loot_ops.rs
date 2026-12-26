//! 抓取结果的删除与可排序分页查询。
//!
//! `loot.list` 固定按主键倒序；界面还需要两种能力：
//! 1. `loot.delete`：删数据库记录，并顺带清掉落在产物目录里的落盘文件；
//! 2. `loot.query`：在完全相同的过滤条件上叠加排序口径（入库时间 / 抓取时间）。
//!
//! 删除只清理 `<数据库目录>/loot` 内的文件；记录里的存储路径若指向别处
//! （手工导入、旧版本迁移），只删库不删盘，避免误删用户文件。
//!
//! 业务读写收口在 `Core` 的强类型方法（[`Core::loot_delete`]、
//! [`Core::loot_query_ordered`]、[`Core::loot_save_many_to_download`]），
//! JSON 路由与 Tauri 命令只负责参数解析与结果序列化。

use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use smartlink_core::ai::types::ToolError;
use smartlink_core::database::loot_ops::query_ordered;
use smartlink_core::database::{LootFilter, LootOrder};

use super::{Core, loot};

/// 排序参数缺省值：与 `loot.list` 的历史口径一致（最新入库在前）。
const DEFAULT_ORDER_TOKEN: &str = "id_desc";

/// 排序参数不认识时的提示文案里列出的合法取值。
const ORDER_TOKENS_HINT: &str = "id_desc / captured_desc / captured_asc";

/// 删除回执；序列化形状与旧 `loot.delete` 回包一致。
#[derive(Debug, Serialize)]
pub struct LootDeleteResult {
    /// 是否已删除；成功路径恒为 true。
    pub deleted: bool,
    /// 被删除条目的主键。
    pub id: i64,
}

/// 带排序口径的分页结果；序列化形状与旧 `loot.query` 回包一致。
#[derive(Debug, Serialize)]
pub struct LootOrderedPage {
    /// 满足过滤条件的总条数。
    pub total: i64,
    /// 实际采用的每页条数（已夹紧）。
    pub limit: u32,
    /// 本页跳过的条数。
    pub offset: u32,
    /// 回包带回的规范排序 token，供前端原样回传。
    pub order: &'static str,
    /// 当前页条目，按指定排序口径排列。
    pub items: Vec<loot::LootListItem>,
}

/// 批量另存成功的单条记录。
#[derive(Debug, Serialize)]
pub struct LootSavedEntry {
    /// loot 主键。
    pub id: i64,
    /// 落盘后的绝对路径。
    pub path: String,
}

/// 批量另存失败的单条记录。
#[derive(Debug, Serialize)]
pub struct LootFailedEntry {
    /// loot 主键。
    pub id: i64,
    /// 可直接展示给用户的中文错误原因。
    pub error: String,
}

/// 批量另存回执：成败分表，逐条失败不影响其余条目。
#[derive(Debug, Serialize)]
pub struct LootSaveManyResult {
    /// 已成功落盘的条目。
    pub saved: Vec<LootSavedEntry>,
    /// 失败的条目与原因。
    pub failed: Vec<LootFailedEntry>,
}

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

/// 删除一条抓取记录（JSON 入口：解析 id 后调用强类型服务）。
async fn delete(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let id = loot::parse_loot_id(params)?;
    let result = core.loot_delete(id).await?;
    loot::to_json_value(&result)
}

/// 按指定排序口径分页查询抓取结果（JSON 入口：解析参数后调用强类型服务）。
async fn query(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let order = resolve_order(params)?;
    let filter = loot::build_loot_filter(params)?;
    let page = core
        .loot_query_ordered(
            &filter,
            order,
            loot::param_opt_u32(params, "limit"),
            loot::param_opt_u32(params, "offset"),
        )
        .await?;
    loot::to_json_value(&page)
}

impl Core {
    /// 解析排序参数：缺省与纯空白回落主键倒序，无法识别时报参数错误。
    ///
    /// 与 JSON 入口的 `resolve_order` 分开：前端会先把空白串删掉，直接调用方
    /// 传空串则视为未指定；JSON 路由保持历史口径，把空白串当非法值报错。
    pub fn parse_loot_order(raw: Option<&str>) -> Result<LootOrder, ToolError> {
        let token =
            raw.map(str::trim).filter(|value| !value.is_empty()).unwrap_or(DEFAULT_ORDER_TOKEN);
        LootOrder::parse(token).ok_or_else(|| {
            ToolError::invalid(format!("`order` 只接受 {ORDER_TOKENS_HINT}，收到 `{token}`"))
        })
    }

    /// 删除一条抓取记录。
    ///
    /// 先 `get` 拿存储路径再删行：行删掉之后路径就取不到了。
    /// 记录不存在时返回 `NOT_FOUND`，与 `loot.show` 的判定口径一致。
    pub async fn loot_delete(&self, id: i64) -> Result<LootDeleteResult, ToolError> {
        let repository = self.db.loot();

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
        remove_storage_file(self, record.storage_path.as_deref()).await;

        tracing::info!(loot_id = id, "抓取记录已删除");
        Ok(LootDeleteResult { deleted: true, id })
    }

    /// 按指定排序口径分页查询抓取结果。
    pub async fn loot_query_ordered(
        &self,
        filter: &LootFilter,
        order: LootOrder,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<LootOrderedPage, ToolError> {
        let (limit, offset) = loot::normalize_page_window(limit, offset);

        let total = self
            .db
            .loot()
            .count_filtered(filter)
            .await
            .map_err(|error| ToolError::api("DB_ERROR", format!("统计 loot 失败：{error}")))?;
        let records =
            query_ordered(self.db.pool(), filter, order, i64::from(limit), i64::from(offset))
                .await
                .map_err(|error| ToolError::api("DB_ERROR", format!("查询 loot 失败：{error}")))?;

        Ok(LootOrderedPage {
            total,
            limit,
            offset,
            order: order_token(order),
            items: records.iter().map(loot::summarize).collect(),
        })
    }

    /// 批量把选中的 loot 落盘到指定下载目录。
    ///
    /// `names` 与 `ids` 按下标对齐；越界或缺失的位置回落到默认文件名。
    /// 失败项按条目独立回报，不阻断其余条目。
    pub async fn loot_save_many_to_download(
        &self,
        ids: &[i64],
        names: Option<&[String]>,
        dir: &Path,
    ) -> LootSaveManyResult {
        let mut saved = Vec::with_capacity(ids.len());
        let mut failed = Vec::new();

        for (index, id) in ids.iter().copied().enumerate() {
            let name = name_at(names, index);
            match loot::save_loot_file_checked(self, id, dir, name.as_deref()).await {
                Ok((target, size_bytes)) => {
                    tracing::info!(
                        loot_id = id,
                        size_bytes,
                        path = %target.display(),
                        "loot 已保存到本地"
                    );
                    saved.push(LootSavedEntry { id, path: target.display().to_string() });
                }
                // 失败项保留带错误码前缀的完整文案，前端直接进 Toast 的 warn 文案。
                Err(error) => failed.push(LootFailedEntry { id, error: error.to_string() }),
            }
        }

        LootSaveManyResult { saved, failed }
    }
}

/// 按下标取文件名：缺失、越界都回 `None`，由落盘逻辑用默认名兜底。
fn name_at(names: Option<&[String]>, index: usize) -> Option<String> {
    names.and_then(|list| list.get(index)).cloned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use smartlink_core::database::LootFilter;

    use super::{Core, DEFAULT_ORDER_TOKEN, LootOrder, name_at, order_token, resolve_order};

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

    /// 强类型排序解析：缺省与空白走默认，非法值报兼容文案。
    #[test]
    fn parse_loot_order_defaults_blank_and_rejects_unknown() {
        assert_eq!(Core::parse_loot_order(None).unwrap(), LootOrder::IdDesc);
        assert_eq!(Core::parse_loot_order(Some("  ")).unwrap(), LootOrder::IdDesc);
        assert_eq!(
            Core::parse_loot_order(Some(" captured_asc ")).unwrap(),
            LootOrder::CapturedAtAsc
        );

        let error = Core::parse_loot_order(Some("captured")).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("captured"));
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

    /// 空库上的强类型排序查询返回兼容分页信封并带回规范排序 token。
    #[tokio::test]
    async fn loot_query_ordered_returns_empty_page_with_order_token() {
        let core = Core::new_for_test().await;
        let page = core
            .loot_query_ordered(&LootFilter::default(), LootOrder::CapturedAtAsc, Some(10), None)
            .await
            .expect("空库排序查询必须成功");
        assert_eq!(page.total, 0);
        assert_eq!(page.limit, 10);
        assert_eq!(page.offset, 0);
        assert_eq!(page.order, "captured_asc");
        assert!(page.items.is_empty());
    }

    /// 空选择批量另存直接返回空表，不触碰目录。
    #[tokio::test]
    async fn loot_save_many_empty_selection_returns_empty_result() {
        let core = Core::new_for_test().await;
        let result = core.loot_save_many_to_download(&[], None, std::path::Path::new(".")).await;
        assert!(result.saved.is_empty());
        assert!(result.failed.is_empty());
    }
}
