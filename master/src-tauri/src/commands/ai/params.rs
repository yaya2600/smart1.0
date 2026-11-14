//! AI 命令的入参解析、错误映射与前端视图折叠。
//!
//! 前端把 8 个动作压在同一份扁平 JSON 里，且两套键风格共存：
//! 启动用 `session_id`，动作参数用 `runId` / `callId`。这里只做「取值 + 归一」，
//! 不做业务判定，也不接触 `Core`。

use serde::Serialize;
use serde_json::Value;
use smartlink_core::ai::run::{AiRunError, RunSnapshot};
use smartlink_core::ai::run_store::ToolCallRecord;

/// 确认范围：只批当前这一批。
const SCOPE_ONCE: &str = "once";
/// 确认范围：本 run 内同类动作不再询问。
const SCOPE_RUN: &str = "run";

/// 处置方式：允许重试该次工具调用。
const RESOLUTION_RETRY: &str = "retry";
/// 处置方式：放弃该次工具调用。
const RESOLUTION_ABANDON: &str = "abandon";

/// 取出请求体里的 JSON。
///
/// `InvokeBody` 没有 `deserialize` 方法，只能手工取两个变体；
/// `Raw` 只在前端显式传原始字节时出现，这里按 JSON 字节解析以保持兼容。
pub(super) fn request_json(body: &tauri::ipc::InvokeBody) -> Result<Value, String> {
    match body {
        tauri::ipc::InvokeBody::Json(value) => Ok(value.clone()),
        tauri::ipc::InvokeBody::Raw(bytes) => serde_json::from_slice(bytes)
            .map_err(|error| format!("INVALID_ARGS: 请求体不是合法 JSON：{error}")),
    }
}

/// 按候选键顺序取第一个非空白字符串；返回原值（不裁剪）。
pub(super) fn pick_str(body: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| match body.get(*key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    })
}

/// 取可选字符串参数；缺省、`null`、空白串统一折叠成 `None`。
pub(super) fn optional_text(body: &Value, key: &str) -> Option<String> {
    match body.get(key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        _ => None,
    }
}

/// 按候选键顺序取第一个无符号整数；浮点与字符串一律视为缺省。
pub(super) fn pick_u64(body: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| body.get(*key).and_then(Value::as_u64))
}

/// 取必填 runId；`runId` 与 `run_id` 两套键名都接受。
pub(super) fn required_run_id(body: &Value) -> Result<String, String> {
    pick_str(body, &["runId", "run_id"]).ok_or_else(|| "INVALID_ARGS: 缺少 runId".to_owned())
}

/// 把 `scope` 折成 `approve_for_run`；缺省按 `once` 处理，不扩大授权范围。
pub(super) fn parse_scope(scope: Option<&str>) -> Result<bool, String> {
    let text = scope.map_or("", str::trim);
    if text.is_empty() || text == SCOPE_ONCE {
        return Ok(false);
    }
    if text == SCOPE_RUN {
        return Ok(true);
    }
    Err(format!("INVALID_ARGS: 未知 scope：{text}"))
}

/// 把 `resolution` 折成 `retry` 布尔；缺省按 `abandon` 处理（保守，不自动重放）。
pub(super) fn parse_resolution(resolution: Option<&str>) -> Result<bool, String> {
    let text = resolution.map_or("", str::trim);
    if text == RESOLUTION_RETRY {
        return Ok(true);
    }
    if text.is_empty() || text == RESOLUTION_ABANDON {
        return Ok(false);
    }
    Err(format!("INVALID_ARGS: 未知 resolution：{text}"))
}

/// `AiRunError` → 前端可读字符串，统一 `CODE: 中文正文` 形态。
///
/// 前端 `isRunGoneError` 只按小写 needle（`404` / `not_found` / `run not found`）
/// 判断「run 已不存在」，所以这里必须带稳定英文码，不能只交中文正文。
pub(super) fn ai_command_error(error: AiRunError) -> String {
    match error {
        AiRunError::Disabled(reason) => format!("AI_DISABLED: AI 不可用：{reason}"),
        AiRunError::UnknownProvider(id) => format!("AI_UNKNOWN_PROVIDER: 未知供应商：{id}"),
        AiRunError::UnknownModel { provider, model } => {
            format!("AI_UNKNOWN_MODEL: 供应商 `{provider}` 不支持模型 `{model}`")
        }
        AiRunError::NotFound => "RUN_NOT_FOUND: run 不存在".to_owned(),
        AiRunError::Forbidden => "RUN_FORBIDDEN: 只有发起该 run 的操作员可以确认或取消".to_owned(),
        AiRunError::InvalidState(reason) => {
            format!("INVALID_RUN_STATE: 当前状态不允许该操作：{reason}")
        }
        AiRunError::InvalidTransition { from, to } => {
            format!("INVALID_RUN_TRANSITION: 非法状态跃迁：{from} -> {to}")
        }
        AiRunError::InvalidToken => "INVALID_CONFIRM_TOKEN: 确认令牌无效或已过期".to_owned(),
        AiRunError::InvalidSessionId(reason) => {
            format!("INVALID_SESSION_ID: 会话 ID 不合法：{reason}")
        }
        AiRunError::Internal(reason) => format!("AI_INTERNAL: AI 内部错误：{reason}"),
        AiRunError::InvalidTier(tier) => format!("INVALID_TIER: 未知预算档位：{tier}"),
        AiRunError::DeepNotConfirmed => {
            "DEEP_NOT_CONFIRMED: 深读档需要显式确认：请带上 deep_confirmed=true".to_owned()
        }
        AiRunError::BudgetPreExceeded { estimated, budget } => {
            format!("BUDGET_EXCEEDED: 上下文超出预算（估算 {estimated} token，可用 {budget}）")
        }
    }
}

/// 前端 `AiToolCall` 的镜像；字段名与 `aiRunTypes.ts` 一一对应。
#[derive(Debug, Serialize)]
pub(super) struct ToolCallView {
    /// 模型给出的调用 ID。
    pub(super) call_id: String,
    /// 工具名。
    pub(super) tool: String,
    /// 状态编码（pending / running / completed / failed / unknown / abandoned）。
    pub(super) status: &'static str,
    /// 占位时间（Unix 毫秒）。
    pub(super) started_at_ms: u64,
    /// 完成时间（Unix 毫秒）；未回填为 `null`。
    pub(super) finished_at_ms: Option<u64>,
}

/// 把持久化记录折成前端结构；敏感字段（参数哈希、结果正文）一律不外泄。
pub(super) fn tool_call_views(records: &[ToolCallRecord]) -> Vec<ToolCallView> {
    records
        .iter()
        .map(|record| ToolCallView {
            call_id: record.call_id.clone(),
            tool: record.tool.clone(),
            status: record.status.as_str(),
            started_at_ms: record.started_at_ms,
            finished_at_ms: record.finished_at_ms,
        })
        .collect()
}

/// 快照 → JSON；序列化失败属于进程内部问题，按 `AI_INTERNAL` 上报。
pub(super) fn snapshot_value(snapshot: RunSnapshot) -> Result<Value, String> {
    serde_json::to_value(snapshot).map_err(|error| format!("AI_INTERNAL: 快照序列化失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 两套键名都要能取到值，`runId` 优先。
    #[test]
    fn picks_run_id_from_both_key_styles() {
        let body = json!({ "runId": "run-1" });
        assert_eq!(required_run_id(&body).expect("应取到 runId"), "run-1");
        let body = json!({ "run_id": "run-2" });
        assert_eq!(required_run_id(&body).expect("应取到 run_id"), "run-2");
        assert!(required_run_id(&json!({})).is_err());
    }

    /// 显式 `null`、空串与缺省在启动参数上必须等价。
    #[test]
    fn optional_text_treats_null_and_blank_as_missing() {
        let body = json!({ "provider": null, "model": "  " });
        assert_eq!(optional_text(&body, "provider"), None);
        assert_eq!(optional_text(&body, "model"), None);
        assert_eq!(optional_text(&json!({ "model": " gpt " }), "model"), Some("gpt".to_owned()));
    }

    /// scope 缺省按 once 处理；未知取值必须拒绝而不是放宽授权。
    #[test]
    fn scope_defaults_to_once() {
        assert_eq!(parse_scope(None), Ok(false));
        assert_eq!(parse_scope(Some(" once ")), Ok(false));
        assert_eq!(parse_scope(Some("run")), Ok(true));
        assert!(parse_scope(Some("all")).is_err());
    }

    /// resolution 缺省按放弃处理；只有显式 retry 才允许重放。
    #[test]
    fn resolution_defaults_to_abandon() {
        assert_eq!(parse_resolution(None), Ok(false));
        assert_eq!(parse_resolution(Some("abandon")), Ok(false));
        assert_eq!(parse_resolution(Some("retry")), Ok(true));
        assert!(parse_resolution(Some("force")).is_err());
    }

    /// 「run 不存在」必须带前端可识别的小写片段，否则界面不会收敛本地轮次。
    #[test]
    fn not_found_carries_frontend_needle() {
        let text = ai_command_error(AiRunError::NotFound).to_lowercase();
        assert!(text.contains("not_found"), "前端 isRunGoneError 依赖 not_found 片段：{text}");
        // 其它错误同样要带英文码前缀，便于页面分类。
        let disabled = ai_command_error(AiRunError::Disabled("缺 key".to_owned()));
        assert!(disabled.starts_with("AI_DISABLED: "));
    }

    /// Raw 变体按 JSON 字节解析；非法字节返回参数错误而不是 panic。
    #[test]
    fn raw_body_is_parsed_as_json() {
        let body = tauri::ipc::InvokeBody::Raw(br#"{"action":"status"}"#.to_vec());
        assert_eq!(request_json(&body).expect("应解析成功")["action"], json!("status"));
        let broken = tauri::ipc::InvokeBody::Raw(b"not-json".to_vec());
        assert!(request_json(&broken).is_err());
    }
}
