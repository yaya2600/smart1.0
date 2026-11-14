//! job 队列查询命令。
//!
//! 对应旧 REST 的 `GET /jobs` 与 `GET /jobs/{agent_id}/{request_id}`。
//! 单进程之后没有 HTTP 查询串，过滤条件直接从工具参数（JSON）里取，
//! 形状保持与旧 `JobPage` / `JobSummary` 一致，前端与 AI 工具无需改判读逻辑。

use serde_json::{Value, json};
use smartlink_core::agents::QueuedJob;
use smartlink_core::ai::types::ToolError;

use super::{Core, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};

/// `job.list` / `job.show` 的分发入口；命令名不匹配时返回 `None`。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "job.list" => list(core, params).await,
        "job.show" => show(core, params).await,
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
/// 旧前端有时把 `command_id` 当字符串传，这里统一吃下，避免同一语义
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
/// 与旧 teamserver 的 `parse_hex_u32` 保持同一口径，agent id 与
/// request id 都走这条路径。
fn parse_hex_u32(value: &str) -> Option<u32> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    u32::from_str_radix(digits, 16).ok()
}

/// agent 过滤值归一化为八位大写十六进制；非法值直接报参数错误。
fn normalize_agent_filter(value: Option<&str>) -> Result<Option<String>, ToolError> {
    value
        .map(|raw| {
            parse_hex_u32(raw)
                .map(|parsed| format!("{parsed:08X}"))
                .ok_or_else(|| ToolError::invalid(format!("agent id `{raw}` 不是合法十六进制")))
        })
        .transpose()
}

/// request id 过滤值归一化为无前导零的大写十六进制。
fn normalize_request_filter(value: Option<&str>) -> Result<Option<String>, ToolError> {
    value
        .map(|raw| {
            parse_hex_u32(raw)
                .map(|parsed| format!("{parsed:X}"))
                .ok_or_else(|| ToolError::invalid(format!("request id `{raw}` 不是合法十六进制")))
        })
        .transpose()
}

/// 子串过滤：过滤器缺省表示放行，给了就必须命中。
fn contains_filter(haystack: &str, needle: Option<&str>) -> bool {
    needle.is_none_or(|needle| haystack.contains(needle))
}

/// 可选字段的子串过滤：字段本身为空串时视为「没有这个字段」，
/// 只有显式给了过滤器才算不匹配。
fn optional_contains_filter(value: Option<&str>, needle: Option<&str>) -> bool {
    needle.is_none_or(|needle| value.is_some_and(|value| value.contains(needle)))
}

/// 把队列条目压成旧 REST 的 `JobSummary` 形状。
///
/// `request_id` 用十六进制且不带前导零，与旧版 `format!("{:X}")` 一致；
/// `agent_id` 固定八位，方便前端排序与对齐。
fn summarize(queued_job: &QueuedJob) -> Value {
    json!({
        "agent_id": format!("{:08X}", queued_job.agent_id),
        "command_id": queued_job.job.command,
        "request_id": format!("{:X}", queued_job.job.request_id),
        "task_id": queued_job.job.task_id,
        "command_line": queued_job.job.command_line,
        "created_at": queued_job.job.created_at,
        // 单机部署里 operator 恒为 "local"；旧 REST 把空串折叠成 null。
        "operator": (!queued_job.job.operator.is_empty()).then_some(queued_job.job.operator.clone()),
        "payload_size": queued_job.job.payload.len(),
    })
}

/// 列出所有 agent 的待执行队列，支持过滤与分页。
async fn list(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_filter = normalize_agent_filter(param_opt_str(params, "agent_id"))?;
    let request_filter = normalize_request_filter(param_opt_str(params, "request_id"))?;
    let operator_filter = param_opt_str(params, "operator");
    let command_filter = param_opt_str(params, "command");
    let task_filter = param_opt_str(params, "task_id");
    let command_id_filter = param_opt_u32(params, "command_id");

    // limit 未给时取默认值；给了也夹到上限，防止一次拉爆内存。
    let limit = param_opt_u32(params, "limit")
        .unwrap_or(DEFAULT_PAGE_LIMIT)
        .clamp(1, MAX_PAGE_LIMIT) as usize;
    let offset = param_opt_u32(params, "offset").unwrap_or(0) as usize;

    let items: Vec<Value> = core
        .agents
        .queued_jobs_all()
        .await
        .into_iter()
        .filter(|queued_job| {
            agent_filter
                .as_deref()
                .is_none_or(|agent| format!("{:08X}", queued_job.agent_id) == agent)
                && request_filter
                    .as_deref()
                    .is_none_or(|request| format!("{:X}", queued_job.job.request_id) == request)
                && command_id_filter.is_none_or(|command_id| queued_job.job.command == command_id)
                && contains_filter(queued_job.job.command_line.as_str(), command_filter)
                && contains_filter(queued_job.job.task_id.as_str(), task_filter)
                && optional_contains_filter(
                    (!queued_job.job.operator.is_empty())
                        .then_some(queued_job.job.operator.as_str()),
                    operator_filter,
                )
        })
        .map(|queued_job| summarize(&queued_job))
        .collect();

    let total = items.len();
    let page: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();

    Ok(json!({
        "total": total,
        "limit": limit,
        "offset": offset,
        "items": page,
    }))
}

/// 查询单个排队任务；不存在时返回 `not_found` 而不是空对象。
async fn show(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_raw = param_opt_str(params, "agent_id")
        .ok_or_else(|| ToolError::invalid("缺少字符串参数 `agent_id`"))?;
    let request_raw = param_opt_str(params, "request_id")
        .ok_or_else(|| ToolError::invalid("缺少字符串参数 `request_id`"))?;

    let agent =
        normalize_agent_filter(Some(agent_raw))?.expect("显式传入的 agent_id 归一化后必定有值");
    let request = normalize_request_filter(Some(request_raw))?
        .expect("显式传入的 request_id 归一化后必定有值");

    core.agents
        .queued_jobs_all()
        .await
        .iter()
        .find(|queued_job| {
            format!("{:08X}", queued_job.agent_id) == agent
                && format!("{:X}", queued_job.job.request_id) == request
        })
        .map(summarize)
        .ok_or_else(|| {
            ToolError::not_found(format!(
                "agent {agent} 的排队任务 {request} 不存在（可能已被 agent 取走）"
            ))
        })
}
