//! M0 只读工具集：定义、参数校验、调用分发与统一返回信封。
//!
//! 所有工具都是只读的：不改变 teamserver 状态，不触碰 agent。工具描述里
//! 只写“查看/列出/读取”，刻意不出现任何写动词，避免模型误判能力边界。

use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::client::TeamserverClient;
use crate::error::{ErrorCode, ToolError};
use crate::policy;

/// 工具名：teamserver 健康状态 + 当前操作员。
pub const TOOL_SMARTLINK_STATUS: &str = "smartlink_status";
/// 工具名：列出 agent 会话。
pub const TOOL_AGENT_LIST: &str = "agent_list";
/// 工具名：查看单个 agent 详情。
pub const TOOL_AGENT_SHOW: &str = "agent_show";
/// 工具名：读取 agent 的持久化输出。
pub const TOOL_AGENT_OUTPUT: &str = "agent_output";
/// 工具名：查询审计日志。
pub const TOOL_AUDIT_LIST: &str = "audit_list";

/// 列表类工具的默认返回条数。
pub const DEFAULT_PAGE_LIMIT: u64 = 50;
/// `agent_output` 的默认返回条数：输出条目通常比 agent 列表更长，给宽一点。
pub const DEFAULT_OUTPUT_LIMIT: u64 = 100;
/// 单页最大返回条数，与 teamserver 审计接口的上限（500）保持一致。
pub const MAX_PAGE_LIMIT: u64 = 500;
/// `offset` 上限：防止模型传入天文数字，让服务端做无意义的跳过。
pub const MAX_OFFSET: u64 = 1_000_000;
/// `since` 游标上限：teamserver 用 `i64` 存储输出行号。
pub const MAX_SINCE: u64 = i64::MAX as u64;

/// 单个工具的静态元数据。
#[derive(Debug, Clone)]
pub struct ToolDefinition {
    /// 工具名，MCP `tools/list` 的 `name`。
    pub name: &'static str,
    /// 面向模型的说明。必须中文、必须出现“只读”字样。
    pub description: &'static str,
    /// 入参 JSON Schema。`additionalProperties: false` 表示不接受透传参数。
    pub input_schema: Value,
}

/// 工具执行后的分页元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMeta {
    /// 本次工具调用耗时，单位毫秒。
    pub duration_ms: u64,
    /// 是否因为分页上限而截断了结果。
    pub truncated: bool,
    /// 下一页的游标；没有更多数据时为 `None`。
    pub next_cursor: Option<String>,
}

/// 一次成功的工具调用。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSuccess {
    /// 工具自己的业务数据，直接放进信封的 `data`。
    pub data: Value,
    /// 分页与耗时信息。
    pub meta: ToolMeta,
}

/// 内部使用：不含耗时的结果，耗时由 [`call_tool`] 统一补上。
struct ToolData {
    /// 业务数据。
    data: Value,
    /// 是否被截断。
    truncated: bool,
    /// 下一页游标。
    next_cursor: Option<String>,
}

impl ToolData {
    /// 单条结果，没有分页概念。
    fn plain(data: Value) -> Self {
        Self { data, truncated: false, next_cursor: None }
    }
}

/// 返回全部工具定义。顺序就是 `tools/list` 的输出顺序。
#[must_use]
pub fn definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: TOOL_SMARTLINK_STATUS,
            description: "只读：查看 SmartLink teamserver 的健康状态与当前操作员身份（用户名、角色、鉴权方式）。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {},
                "required": [],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_LIST,
            description: "只读：列出当前操作员可见的 agent 会话摘要，可按在线状态过滤并分页。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["active", "inactive", "all"],
                        "description": "按在线状态过滤，默认 all"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT,
                        "description": "返回条数上限，默认 50"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_OFFSET,
                        "description": "跳过条数，默认 0"
                    }
                },
                "required": [],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_SHOW,
            description: "只读：查看单个 agent 的完整详情（主机、用户、进程、监听器、时间戳）。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀；与 agent_list 返回的 AgentID 同一编码"
                    }
                },
                "required": ["agent_id"],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_OUTPUT,
            description: "只读：读取 agent 已落库的输出条目，可用 since 游标增量拉取。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀"
                    },
                    "since": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "只返回行号大于该值的条目；不传表示从头读取"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT,
                        "description": "返回条数上限，默认 100"
                    }
                },
                "required": ["agent_id"],
            }),
        },
        ToolDefinition {
            name: TOOL_AUDIT_LIST,
            description: "只读：查询审计日志（记录最新在前），可按动作名过滤并分页。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT,
                        "description": "返回条数上限，默认 50"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_OFFSET,
                        "description": "跳过条数，默认 0"
                    },
                    "action": {
                        "type": "string",
                        "description": "按审计动作名精确过滤，例如 agent.kill"
                    }
                },
                "required": [],
            }),
        },
    ]
}

/// 调用一个工具。
///
/// 流程固定：先过策略白名单 → 再逐个消费已知参数 → 确认没有剩余参数 →
/// 才发网络请求。任何一步失败都不会产生副作用（M0 全是只读，本来也没有）。
pub async fn call_tool(
    client: &TeamserverClient,
    name: &str,
    arguments: Option<&Map<String, Value>>,
) -> Result<ToolSuccess, ToolError> {
    let policy = policy::authorize_read_only(name)?;
    let started = Instant::now();
    let mut args = Args::new(name, arguments);

    let result = match policy.name {
        TOOL_SMARTLINK_STATUS => {
            args.finish()?;
            ToolData::plain(smartlink_status(client).await?)
        }
        TOOL_AGENT_LIST => {
            let status = args.optional_status()?;
            let limit =
                args.optional_u64("limit", 1, MAX_PAGE_LIMIT)?.unwrap_or(DEFAULT_PAGE_LIMIT);
            let offset = args.optional_u64("offset", 0, MAX_OFFSET)?.unwrap_or(0);
            args.finish()?;
            agent_list(client, status, limit, offset).await?
        }
        TOOL_AGENT_SHOW => {
            let agent_id = args.required_agent_id()?;
            args.finish()?;
            ToolData::plain(agent_show(client, &agent_id).await?)
        }
        TOOL_AGENT_OUTPUT => {
            let agent_id = args.required_agent_id()?;
            let since = args.optional_u64("since", 0, MAX_SINCE)?.map(|value| value as i64);
            let limit =
                args.optional_u64("limit", 1, MAX_PAGE_LIMIT)?.unwrap_or(DEFAULT_OUTPUT_LIMIT);
            args.finish()?;
            agent_output(client, &agent_id, since, limit).await?
        }
        TOOL_AUDIT_LIST => {
            let limit =
                args.optional_u64("limit", 1, MAX_PAGE_LIMIT)?.unwrap_or(DEFAULT_PAGE_LIMIT);
            let offset = args.optional_u64("offset", 0, MAX_OFFSET)?.unwrap_or(0);
            let action = args.optional_str("action")?;
            args.finish()?;
            audit_list(client, limit, offset, action).await?
        }
        // authorize_read_only 保证不会走到这里；保留分支是为了让类型完整。
        other => {
            return Err(ToolError::new(ErrorCode::PolicyDenied, format!("工具 {other} 未实现")));
        }
    };

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(ToolSuccess {
        data: result.data,
        meta: ToolMeta {
            duration_ms,
            truncated: result.truncated,
            next_cursor: result.next_cursor,
        },
    })
}

/// 生成成功信封。
#[must_use]
pub fn success_envelope(tool: &str, success: &ToolSuccess) -> Value {
    json!({
        "ok": true,
        "tool": tool,
        "data": success.data,
        "meta": {
            "duration_ms": success.meta.duration_ms,
            "truncated": success.meta.truncated,
            "next_cursor": success.meta.next_cursor,
        },
    })
}

/// 生成失败信封。
#[must_use]
pub fn error_envelope(tool: &str, error: &ToolError) -> Value {
    json!({
        "ok": false,
        "tool": tool,
        "error": error.to_json(),
    })
}

/// 校验 agent id，并返回应原样传给 teamserver 的文本。
///
/// 语义必须与 `teamserver/src/api/mod.rs::parse_api_agent_id` 完全一致：
/// 去空白 → 去掉可选 `0x` / `0X` 前缀 → 按**十六进制**解析成 `u32`。
/// 因此纯数字 `"256"` 表示 `0x256`，不是十进制 256。这里复刻同一套规则，
/// 只是为了在本地就返回 `INVALID_ARGS`，而不是让服务端回 400。
pub fn validate_agent_id(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ToolError::invalid_args("agent_id 不能为空"));
    }
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    if u32::from_str_radix(digits, 16).is_err() {
        return Err(ToolError::invalid_args(format!(
            "agent_id {trimmed:?} 不是合法的 32 位十六进制 ID（可带 0x 前缀）"
        )));
    }
    Ok(trimmed.to_owned())
}

/// `smartlink_status`：健康检查 + 当前操作员。
async fn smartlink_status(client: &TeamserverClient) -> Result<Value, ToolError> {
    let health = client.get_json("/api/v1/health", &[]).await?;
    let operator = client.get_json("/api/v1/operators/whoami", &[]).await?;
    Ok(json!({ "health": health, "operator": operator }))
}

/// `agent_list`：服务端不支持过滤与分页，全部在客户端完成。
async fn agent_list(
    client: &TeamserverClient,
    status: Option<bool>,
    limit: u64,
    offset: u64,
) -> Result<ToolData, ToolError> {
    let response = client.get_json("/api/v1/agents", &[]).await?;
    let agents = response
        .as_array()
        .ok_or_else(|| ToolError::server_error("GET /agents 的返回值不是数组"))?;

    // status 为 None 表示不过滤；否则按 Active 字段比较。
    let filtered: Vec<&Value> = agents
        .iter()
        .filter(|agent| match status {
            None => true,
            Some(expected) => {
                agent.get("Active").and_then(Value::as_bool).unwrap_or(false) == expected
            }
        })
        .collect();

    let total = filtered.len();
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
    let page_len = usize::try_from(limit).unwrap_or(usize::MAX);
    let end = start.saturating_add(page_len).min(total);
    let items: Vec<Value> = filtered[start..end].iter().map(|agent| (*agent).clone()).collect();
    let returned = items.len();
    let has_more = end < total;

    Ok(ToolData {
        data: json!({
            "items": items,
            "total": total,
            "offset": start,
            "returned": returned,
        }),
        truncated: has_more,
        next_cursor: if has_more { Some(end.to_string()) } else { None },
    })
}

/// `agent_show`：直接透传服务端的脱敏结构。
async fn agent_show(client: &TeamserverClient, agent_id: &str) -> Result<Value, ToolError> {
    let path = format!("/api/v1/agents/{agent_id}");
    client.get_json(&path, &[]).await
}

/// `agent_output`：服务端只接受 `since`，`limit` 在客户端截断。
async fn agent_output(
    client: &TeamserverClient,
    agent_id: &str,
    since: Option<i64>,
    limit: u64,
) -> Result<ToolData, ToolError> {
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(value) = since {
        query.push(("since", value.to_string()));
    }
    let path = format!("/api/v1/agents/{agent_id}/output");
    let page = client.get_json(&path, &query).await?;

    let entries = page
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::server_error("GET /agents/{id}/output 缺少 entries 数组"))?;
    let total = entries.len();
    let end = usize::try_from(limit).unwrap_or(usize::MAX).min(total);
    // 服务端按行号升序返回，取最早的 N 条，配合 next_since 可以连续往前推。
    let returned: Vec<Value> = entries[..end].to_vec();
    let next_since = returned.last().and_then(|entry| entry.get("id")).and_then(Value::as_i64);

    Ok(ToolData {
        data: json!({
            "entries": returned,
            "total": total,
            "next_since": next_since,
        }),
        truncated: end < total,
        next_cursor: next_since.map(|value| value.to_string()),
    })
}

/// `audit_list`：分页交给服务端，`next_cursor` 用下一页的 offset。
async fn audit_list(
    client: &TeamserverClient,
    limit: u64,
    offset: u64,
    action: Option<String>,
) -> Result<ToolData, ToolError> {
    let mut query: Vec<(&str, String)> =
        vec![("limit", limit.to_string()), ("offset", offset.to_string())];
    if let Some(value) = action {
        query.push(("action", value));
    }
    let page = client.get_json("/api/v1/audit", &query).await?;

    let returned =
        page.get("items").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0) as u64;
    let total = page.get("total").and_then(Value::as_u64).unwrap_or(0);
    let next = offset.saturating_add(returned);
    let has_more = next < total;

    Ok(ToolData {
        data: page,
        truncated: has_more,
        next_cursor: if has_more { Some(next.to_string()) } else { None },
    })
}

/// 参数读取器：按 key 逐个取走参数，最后要求“一个都不剩”。
///
/// 剩余参数非空即报 `INVALID_ARGS`。这是刻意的：M0 不做任何参数透传，
/// 模型多写一个字段也说明它对我们能力的理解跑偏了，应当立刻纠正。
struct Args<'a> {
    /// 请求里的工具名，仅用于错误信息。
    tool: &'a str,
    /// 尚未消费的参数。
    rest: Map<String, Value>,
}

impl<'a> Args<'a> {
    /// 复制一份参数表，避免修改调用方的对象。
    fn new(tool: &'a str, arguments: Option<&Map<String, Value>>) -> Self {
        Self { tool, rest: arguments.cloned().unwrap_or_default() }
    }

    /// 取走一个参数。显式 `null` 视同没传，避免客户端把可选参数写成 null 时报类型错。
    fn take(&mut self, key: &str) -> Option<Value> {
        match self.rest.remove(key) {
            Some(Value::Null) | None => None,
            Some(value) => Some(value),
        }
    }

    /// 取可选字符串。
    fn optional_str(&mut self, key: &str) -> Result<Option<String>, ToolError> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(other) => Err(self.type_error(key, "字符串", &other)),
        }
    }

    /// 取可选非负整数，并检查范围。
    ///
    /// 同时接受数字和“数字字符串”，因为部分 MCP 宿主会把所有参数都序列化成字符串。
    fn optional_u64(&mut self, key: &str, min: u64, max: u64) -> Result<Option<u64>, ToolError> {
        let Some(value) = self.take(key) else {
            return Ok(None);
        };
        let parsed = match &value {
            Value::Number(number) => number.as_u64(),
            Value::String(text) => text.trim().parse::<u64>().ok(),
            _ => None,
        };
        let Some(number) = parsed else {
            return Err(self.type_error(key, "非负整数", &value));
        };
        if number < min || number > max {
            return Err(self.invalid(format!("参数 {key} 超出范围 [{min}, {max}]，收到 {number}")));
        }
        Ok(Some(number))
    }

    /// 取 `status` 过滤条件：`all` / `active` / `inactive`。
    fn optional_status(&mut self) -> Result<Option<bool>, ToolError> {
        match self.optional_str("status")? {
            None => Ok(None),
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "all" => Ok(None),
                "active" => Ok(Some(true)),
                "inactive" => Ok(Some(false)),
                other => Err(self.invalid(format!(
                    "参数 status 只能是 active / inactive / all，收到 {other:?}"
                ))),
            },
        }
    }

    /// 取必填的 `agent_id`。
    ///
    /// 数字按十进制文本处理，之后仍按十六进制校验，与 teamserver 的解释保持一致。
    fn required_agent_id(&mut self) -> Result<String, ToolError> {
        let Some(value) = self.take("agent_id") else {
            return Err(self.invalid("缺少必填参数 agent_id"));
        };
        let raw = match &value {
            Value::String(text) => text.clone(),
            Value::Number(number) => match number.as_u64() {
                Some(number) => number.to_string(),
                None => {
                    return Err(self.type_error("agent_id", "非负整数或字符串", &value));
                }
            },
            _ => return Err(self.type_error("agent_id", "非负整数或字符串", &value)),
        };
        validate_agent_id(&raw)
    }

    /// 结束参数解析：还有剩余参数就是未知参数。
    ///
    /// 显式 `null` 视同“没传”：客户端常把可选参数统一写成 `null`，
    /// 这种写法不应触发“未知参数”。其他值一律按未知参数拒绝。
    fn finish(mut self) -> Result<(), ToolError> {
        self.rest.retain(|_, value| !value.is_null());
        if self.rest.is_empty() {
            return Ok(());
        }
        let mut names: Vec<&str> = self.rest.keys().map(String::as_str).collect();
        names.sort_unstable();
        Err(ToolError::invalid_args(format!(
            "工具 {} 不支持参数：{}（M0 只读工具不接受透传参数）",
            self.tool,
            names.join(", ")
        )))
    }

    /// 拼一条带工具名前缀的参数错误。
    fn invalid(&self, message: impl Into<String>) -> ToolError {
        ToolError::invalid_args(format!("工具 {}：{}", self.tool, message.into()))
    }

    /// 拼一条类型错误。
    fn type_error(&self, key: &str, expected: &str, value: &Value) -> ToolError {
        self.invalid(format!("参数 {key} 必须是{expected}，收到 {}", describe_json(value)))
    }
}

/// 把任意 JSON 值压成一小段可读文本，避免错误信息被大对象撑爆。
fn describe_json(value: &Value) -> String {
    /// 错误信息里单个值的最大展示字符数。
    const MAX_PREVIEW_CHARS: usize = 60;
    let text = value.to_string();
    if text.chars().count() <= MAX_PREVIEW_CHARS {
        return text;
    }
    let mut preview: String = text.chars().take(MAX_PREVIEW_CHARS).collect();
    preview.push('…');
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个参数读取器，工具名用真实注册名。
    fn make_args(tool: &'static str, raw: Value) -> Args<'static> {
        let map = raw.as_object().cloned().unwrap();
        Args::new(tool, Some(&map))
    }

    #[test]
    fn definitions_are_all_read_only_in_wording() {
        for definition in definitions() {
            assert!(
                definition.description.starts_with("只读"),
                "工具 {} 的描述必须以“只读”开头",
                definition.name
            );
            // 工具描述里不该出现写动词，否则模型会尝试让只读工具“删/停/改”。
            for forbidden in ["删除", "停止", "修改", "执行命令", "上传", "下载"] {
                assert!(
                    !definition.description.contains(forbidden),
                    "工具 {} 的描述包含写动词 {forbidden}",
                    definition.name
                );
            }
            assert_eq!(definition.input_schema["additionalProperties"], false);
        }
    }

    #[test]
    fn definitions_expose_expected_names() {
        let names: Vec<&str> = definitions().iter().map(|definition| definition.name).collect();
        assert_eq!(
            names,
            vec![
                TOOL_SMARTLINK_STATUS,
                TOOL_AGENT_LIST,
                TOOL_AGENT_SHOW,
                TOOL_AGENT_OUTPUT,
                TOOL_AUDIT_LIST,
            ]
        );
    }

    #[test]
    fn validate_agent_id_accepts_hex_forms() {
        assert_eq!(validate_agent_id("1f").unwrap(), "1f");
        assert_eq!(validate_agent_id("0x1F").unwrap(), "0x1F");
        assert_eq!(validate_agent_id("  0X0a  ").unwrap(), "0X0a");
        assert_eq!(validate_agent_id("256").unwrap(), "256");
        assert_eq!(validate_agent_id("ffffffff").unwrap(), "ffffffff");
    }

    #[test]
    fn validate_agent_id_rejects_bad_values() {
        for raw in ["", "   ", "0x", "xyz", "100000000", "-1", "1 2"] {
            let error = validate_agent_id(raw).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgs, "输入 {raw:?} 应当被拒绝");
        }
    }

    #[test]
    fn unknown_argument_is_rejected() {
        let error = make_args(TOOL_AGENT_LIST, json!({"filter": "x"})).finish().unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
        assert!(error.message.contains("filter"));
    }

    #[test]
    fn null_argument_counts_as_absent() {
        make_args(TOOL_AGENT_LIST, json!({"limit": null})).finish().unwrap();
    }

    #[test]
    fn limit_range_is_enforced() {
        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": 0}));
        assert_eq!(
            args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap_err().code,
            ErrorCode::InvalidArgs
        );

        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": MAX_PAGE_LIMIT + 1}));
        assert_eq!(
            args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap_err().code,
            ErrorCode::InvalidArgs
        );
    }

    #[test]
    fn numeric_strings_are_accepted() {
        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": "25"}));
        assert_eq!(args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap(), Some(25));
    }

    #[test]
    fn floats_and_booleans_are_rejected_as_numbers() {
        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": 1.5}));
        assert_eq!(
            args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap_err().code,
            ErrorCode::InvalidArgs
        );

        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": true}));
        assert_eq!(
            args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap_err().code,
            ErrorCode::InvalidArgs
        );
    }

    #[test]
    fn status_filter_accepts_known_values() {
        let mut args = make_args(TOOL_AGENT_LIST, json!({"status": "ACTIVE"}));
        assert_eq!(args.optional_status().unwrap(), Some(true));

        let mut args = make_args(TOOL_AGENT_LIST, json!({"status": "all"}));
        assert_eq!(args.optional_status().unwrap(), None);

        let mut args = make_args(TOOL_AGENT_LIST, json!({"status": "ghost"}));
        assert_eq!(args.optional_status().unwrap_err().code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn agent_id_accepts_integer_and_string() {
        let mut args = make_args(TOOL_AGENT_SHOW, json!({"agent_id": 31}));
        assert_eq!(args.required_agent_id().unwrap(), "31");

        let mut args = make_args(TOOL_AGENT_SHOW, json!({"agent_id": "0x1f"}));
        assert_eq!(args.required_agent_id().unwrap(), "0x1f");
    }

    #[test]
    fn agent_id_is_required() {
        let mut args = make_args(TOOL_AGENT_SHOW, json!({}));
        let error = args.required_agent_id().unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
        assert!(error.message.contains("agent_id"));
    }

    #[test]
    fn success_envelope_matches_contract() {
        let success = ToolSuccess {
            data: json!({"items": [], "total": 0}),
            meta: ToolMeta { duration_ms: 12, truncated: false, next_cursor: None },
        };
        let envelope = success_envelope(TOOL_AGENT_LIST, &success);
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["tool"], TOOL_AGENT_LIST);
        assert_eq!(envelope["data"]["total"], 0);
        assert_eq!(envelope["meta"]["duration_ms"], 12);
        assert_eq!(envelope["meta"]["truncated"], false);
        assert!(envelope["meta"]["next_cursor"].is_null());
    }

    #[test]
    fn error_envelope_matches_contract() {
        let envelope = error_envelope(TOOL_AGENT_SHOW, &ToolError::invalid_args("缺少参数"));
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["tool"], TOOL_AGENT_SHOW);
        assert_eq!(envelope["error"]["code"], "INVALID_ARGS");
        assert_eq!(envelope["error"]["retryable"], false);
        assert!(envelope["error"]["message"].as_str().unwrap().contains("缺少参数"));
    }

    #[test]
    fn describe_json_truncates_long_values() {
        let long = json!({"a": "x".repeat(200)});
        let preview = describe_json(&long);
        assert!(preview.chars().count() <= 61);
        assert!(preview.ends_with('…'));
    }
}
