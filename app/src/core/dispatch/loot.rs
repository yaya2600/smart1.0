//! loot 与凭据命令。
//!
//! 对应旧 REST 的 `GET /loot` 与 `GET /loot/{id}`。单进程化之后没有 HTTP
//! 查询串，过滤条件直接从工具参数（JSON）里取；返回形状保持旧 `LootPage`
//! 与 base64 信封不变，前端和 AI 工具无需改判读逻辑。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use smartlink_core::ai::tools::runtime::CoreDispatch;
use smartlink_core::ai::types::ToolError;
use smartlink_core::database::{LootFilter, LootRecord};

use super::{Core, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};

/// 凭据在 loot 表里的 `kind` 取值。
///
/// 单进程下凭据不单独建表，靠这个标记从 loot 里分流；
/// 比较时统一忽略大小写，兼容历史写入的大小写不一致。
pub(super) const CREDENTIAL_KIND: &str = "credential";

/// `loot.list` / `loot.show` / `loot.download` 的分发入口。
///
/// 命令名不匹配时返回 `None`，交给分发层下一个业务域。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "loot.list" => list(core, params).await,
        // 旧会话层把 show 与 download 都映射到同一个 `GET /loot/{id}`，
        // 且强制走 base64 信封。这里保持同一行为，不引入第二种形状。
        "loot.show" | "loot.download" => read(core, params).await,
        // 凭据是 `kind = "credential"` 的 loot 子集；单进程下不再单开一张表，
        // 只在查询侧固定 kind，写入路径仍走 loot 落库。
        "credential.list" => list_credentials(core, params).await,
        "credential.show" => show_credential(core, params).await,
        // 外部工具回灌：写入前先补一条合成 agent，再落 loot。
        "credential.create" => super::credentials::create(core, params).await,
        _ => return None,
    };
    Some(out)
}

/// 读取可选字符串参数；缺省或类型不符时视为「不过滤」。
fn param_opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// 读取可选整数参数（同时接受 JSON 数字与数字字符串）。
///
/// 旧前端把 `limit` / `offset` 当字符串传过，这里统一吃下，避免同一语义
/// 因序列化差异被拒。
fn param_opt_u32(params: &Value, key: &str) -> Option<u32> {
    let value = params.get(key)?;
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok();
    }
    value.as_str().and_then(|text| text.trim().parse::<u32>().ok())
}

/// 十六进制 `u32` 解析：允许可选 `0x` 前缀，空串与非法字符返回 `None`。
///
/// 与旧 teamserver 的 `parse_hex_u32` 同口径，agent id 走这条路径。
fn parse_hex_u32(value: &str) -> Option<u32> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    u32::from_str_radix(digits, 16).ok()
}

/// 时间过滤值清洗：空串视为「不过滤」，其余原样下推到 SQL。
///
/// `captured_at` 在库里存的是 UTC RFC 3339 字符串，SQL 走字符串比较，
/// 因此调用方必须给 `Z` 结尾的 UTC 时间。旧实现用 `time` crate 把带时区
/// 偏移的输入归一到 UTC；单机工具调用不会产生这种输入，这里不做二次
/// 归一，避免为此多引一个依赖。
fn normalize_timestamp_filter(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(ToOwned::to_owned)
}

/// 按旧 `LootQuery` 的口径分页列出 loot。
async fn list(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_filter = param_opt_str(params, "agent_id")
        .map(|raw| {
            parse_hex_u32(raw)
                .ok_or_else(|| ToolError::invalid(format!("agent id `{raw}` 不是合法十六进制")))
        })
        .transpose()?;

    // 旧 REST 的每个文本过滤都是「子串包含」而非精确匹配，保持原样。
    let filter = LootFilter {
        kind_contains: param_opt_str(params, "kind").map(ToOwned::to_owned),
        agent_id: agent_filter,
        name_contains: param_opt_str(params, "name").map(ToOwned::to_owned),
        file_path_contains: param_opt_str(params, "file_path").map(ToOwned::to_owned),
        operator_contains: param_opt_str(params, "operator").map(ToOwned::to_owned),
        command_contains: param_opt_str(params, "command").map(ToOwned::to_owned),
        since: normalize_timestamp_filter(param_opt_str(params, "since")),
        until: normalize_timestamp_filter(param_opt_str(params, "until")),
        ..LootFilter::default()
    };

    // limit 未给时取默认值；给了也夹到上限，防止一次拉爆内存。
    let limit =
        param_opt_u32(params, "limit").unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
    let offset = param_opt_u32(params, "offset").unwrap_or(0);

    let repository = core.db.loot();
    let total = repository
        .count_filtered(&filter)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("统计 loot 失败：{error}")))?;
    let records = repository
        .query_filtered(&filter, i64::from(limit), i64::from(offset))
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("查询 loot 失败：{error}")))?;

    let items: Vec<Value> = records.iter().map(summarize).collect();
    Ok(json!({
        "total": total,
        "limit": limit,
        "offset": offset,
        "items": items,
    }))
}

/// 读取单条 loot 的原始字节，按旧会话协议回 base64 信封。
async fn read(core: &Core, params: &Value) -> Result<Value, ToolError> {
    // id 在旧协议里是字符串；直接调用方可能给 JSON 数字，两种都吃。
    let id = params
        .get("id")
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
        })
        .ok_or_else(|| ToolError::invalid("缺少整数参数 `id`"))?;

    let bytes = core.read_loot(id).await?;
    Ok(json!({
        "encoding": "base64",
        "data": BASE64.encode(bytes),
    }))
}

/// 把单条 loot 记录压成 AI 可读摘要。
///
/// 原始字节绝不进 JSON：一次下载动辄几十 MB，内联会让模型上下文直接爆掉。
/// 需要正文时由 `CoreDispatch::read_loot` 按 id 单独取。
fn summarize(record: &LootRecord) -> Value {
    // download 产物把 task_id 存在 metadata 里；工具层按顶层 task_id 找本轮结果，
    // 所以这里额外摊平一份，省得调用方每次自己钻进 metadata。
    let task_id = record.metadata.as_ref().and_then(|metadata| metadata.get("task_id")).cloned();

    json!({
        "id": record.id,
        // agent 编号统一用八位大写十六进制，与 agent.list 的展示口径一致。
        "agent_id": format!("{:08X}", record.agent_id),
        "kind": record.kind,
        "name": record.name,
        "file_path": record.file_path,
        "size_bytes": record.size_bytes,
        "captured_at": record.captured_at,
        "storage_path": record.storage_path,
        "metadata": record.metadata,
        "task_id": task_id,
        // 旧 REST 的 `has_data` 口径：内联或落盘都算有正文。
        "has_data": record.data.is_some() || record.storage_path.is_some(),
        // 只告诉调用方「正文在库里」还是「正文在磁盘上」，不回传正文本身。
        "has_inline_data": record.data.is_some(),
    })
}

/// 按类型与 agent 分页列出 loot，供 AI 工具回读截图等结果。
pub(super) async fn list_for_tool(
    core: &Core,
    kind: &str,
    agent_id: &str,
    limit: u32,
) -> Result<Value, ToolError> {
    let kind = kind.trim();
    let agent_text = agent_id.trim();

    let filter = LootFilter {
        // 空字符串代表「不按这个维度过滤」，不能当成匹配空 kind。
        kind_exact: (!kind.is_empty()).then(|| kind.to_owned()),
        agent_id: if agent_text.is_empty() {
            None
        } else {
            Some(smartlink_core::parse_agent_id(agent_text).map_err(|error| {
                ToolError::invalid(format!("agent id `{agent_text}` 无效：{error}"))
            })?)
        },
        ..LootFilter::default()
    };

    // limit=0 表示调用方没给；给了也要夹到上限，防止一次拉爆内存。
    let effective_limit = if limit == 0 { DEFAULT_PAGE_LIMIT } else { limit.min(MAX_PAGE_LIMIT) };

    let repository = core.db.loot();
    let records = repository
        .query_filtered(&filter, i64::from(effective_limit), 0)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("查询 loot 失败：{error}")))?;
    let total = repository
        .count_filtered(&filter)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("统计 loot 失败：{error}")))?;

    let items: Vec<Value> = records.iter().map(summarize).collect();
    Ok(json!({
        "items": items,
        "total": total,
        "limit": effective_limit,
    }))
}

/// 按旧 `CredentialQuery` 的口径分页列出凭据。
async fn list_credentials(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_filter = param_opt_str(params, "agent_id")
        .map(|raw| {
            parse_hex_u32(raw)
                .ok_or_else(|| ToolError::invalid(format!("agent id `{raw}` 不是合法十六进制")))
        })
        .transpose()?;

    // 凭据视图固定 kind，其余过滤维度与 loot 列表同口径。
    let filter = LootFilter {
        kind_exact: Some(CREDENTIAL_KIND.to_owned()),
        agent_id: agent_filter,
        name_contains: param_opt_str(params, "name").map(ToOwned::to_owned),
        operator_contains: param_opt_str(params, "operator").map(ToOwned::to_owned),
        command_contains: param_opt_str(params, "command").map(ToOwned::to_owned),
        pattern_contains: param_opt_str(params, "pattern").map(ToOwned::to_owned),
        since: normalize_timestamp_filter(param_opt_str(params, "since")),
        until: normalize_timestamp_filter(param_opt_str(params, "until")),
        ..LootFilter::default()
    };

    let limit =
        param_opt_u32(params, "limit").unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
    let offset = param_opt_u32(params, "offset").unwrap_or(0);

    let repository = core.db.loot();
    let total = repository
        .count_filtered(&filter)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("统计凭据失败：{error}")))?;
    let records = repository
        .query_filtered(&filter, i64::from(limit), i64::from(offset))
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("查询凭据失败：{error}")))?;

    // kind_exact 已在 SQL 侧过滤；这里再兜一层，防止历史脏数据混进凭据视图。
    let items: Vec<Value> = records.iter().filter_map(credential_summary).collect();
    Ok(json!({
        "total": total,
        "limit": limit,
        "offset": offset,
        "items": items,
    }))
}

/// 读取单条凭据详情。
async fn show_credential(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let id = parse_loot_id(params)?;
    let record = core
        .db
        .loot()
        .get(id)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("读取凭据 {id} 失败：{error}")))?
        .filter(|record| record.kind.eq_ignore_ascii_case(CREDENTIAL_KIND))
        .ok_or_else(|| ToolError::not_found(format!("凭据 {id} 不存在")))?;
    credential_summary(&record).ok_or_else(|| ToolError::not_found(format!("凭据 {id} 不存在")))
}

/// 解析 `credential.show` 的 `id`：数字与数字字符串都接受。
fn parse_loot_id(params: &Value) -> Result<i64, ToolError> {
    let value = params.get("id").ok_or_else(|| ToolError::invalid("缺少参数 `id`"))?;
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
        .ok_or_else(|| ToolError::invalid("参数 `id` 必须是整数"))
}

/// 凭据摘要：字段顺序与旧 `CredentialSummary` 一致。
///
/// `content` 只在内联数据存在时回正文；落盘型凭据不在这里读盘，
/// 需要原文时按 id 走 loot 的下载通道，避免列表把大块内容拖进上下文。
fn credential_summary(record: &LootRecord) -> Option<Value> {
    if !record.kind.eq_ignore_ascii_case(CREDENTIAL_KIND) {
        return None;
    }
    let (operator, command_line, task_id) = loot_context_fields(record.metadata.as_ref());
    Some(json!({
        "id": record.id.unwrap_or_default(),
        "agent_id": format!("{:08X}", record.agent_id),
        "name": record.name,
        "captured_at": record.captured_at,
        "operator": operator,
        "command_line": command_line,
        "task_id": task_id,
        "pattern": metadata_string_field(record.metadata.as_ref(), "pattern"),
        "content": record.data.as_deref().map(|data| String::from_utf8_lossy(data).into_owned()),
        "metadata": record.metadata,
    }))
}

/// 从 loot metadata 里摊平操作员、命令行与任务号。
///
/// 这三项由抓取侧写入 `metadata`，旧 REST 在凭据视图里提到顶层，
/// 这里保持同一形状，前端不用为凭据另写一套取值逻辑。
fn loot_context_fields(
    metadata: Option<&Value>,
) -> (Option<String>, Option<String>, Option<String>) {
    let object = metadata.and_then(Value::as_object);
    let operator = object
        .and_then(|value| value.get("operator"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let command_line = object
        .and_then(|value| value.get("command_line"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let task_id = object
        .and_then(|value| value.get("task_id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    (operator, command_line, task_id)
}

/// 读取 metadata 里的字符串字段；缺失或类型不符时返回 `None`。
fn metadata_string_field(metadata: Option<&Value>, key: &str) -> Option<String> {
    metadata
        .and_then(Value::as_object)
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}
