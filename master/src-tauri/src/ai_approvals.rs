//! master 的 AI 审批面板后端。
//!
//! 审批库与 `red-cell-cli` / `red-cell-mcp` 共用同一份 JSONL 文件：
//! - MCP 写工具第一次调用只创建 `Pending` 记录；
//! - 本面板只允许人在 master 里批准或拒绝，绝不提供模型自批入口；
//! - 批准后的一次性 `consent_token` 只随本次返回值下发一次，不落盘、不打日志。
//!
//! 这里刻意不复制 `ai-core` 的校验逻辑，只做参数解析与输出整形：
//! 过期、操作员绑定、高危目标确认、拒绝原因等硬约束全部由审批库执行。

use std::path::PathBuf;

use ai_core::approval::{
    ApprovalStore, DEFAULT_LIST_LIMIT, Decision, MAX_LIST_LIMIT, operator_from_env,
};
use ai_core::error::ToolError;
use serde_json::{Value, json};

/// 审计客户端标识：master 面板与 CLI / MCP 在审计文件里可区分。
const AUDIT_CLIENT: &str = "master";

/// 把前端传来的可选路径解析成审批库；空值回落到环境变量/默认目录。
fn open_store(path: Option<String>) -> Result<ApprovalStore, ToolError> {
    match path.map(|value| value.trim().to_owned()) {
        Some(value) if !value.is_empty() => Ok(ApprovalStore::new(PathBuf::from(value))),
        _ => ApprovalStore::from_env(),
    }
}

/// 解析操作员：显式传入优先，否则读取 `RC_AI_OPERATOR` 等环境变量。
fn resolve_operator(operator: Option<String>) -> String {
    operator
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(operator_from_env)
}

/// 列表条数校验，与 CLI 保持同一契约：缺省 50，0 或超过 500 拒绝。
fn resolve_limit(limit: Option<usize>) -> Result<usize, ToolError> {
    let limit = limit.unwrap_or(DEFAULT_LIST_LIMIT);
    if limit == 0 || limit > MAX_LIST_LIMIT {
        return Err(ToolError::invalid_args(format!(
            "审批列表条数必须在 1..={MAX_LIST_LIMIT} 之间，收到 {limit}"
        )));
    }
    Ok(limit)
}

/// 统一错误信封：前端按 `code` 分支，而不是解析中文说明。
fn error_json(error: ToolError) -> String {
    error.to_json().to_string()
}

/// 列表命令输出：`{ store, total, items }`，与 `red-cell-cli ai approvals list` 对齐。
#[tauri::command]
pub fn ai_approvals_list(store: Option<String>, limit: Option<usize>) -> Result<Value, String> {
    let store = open_store(store).map_err(error_json)?;
    let limit = resolve_limit(limit).map_err(error_json)?;
    let records = store.list(limit).map_err(error_json)?;
    let items: Vec<Value> = records.iter().map(|record| record.public_json()).collect();
    Ok(json!({
        "store": store.path().display().to_string(),
        "total": items.len(),
        "items": items,
    }))
}

/// 详情命令输出：`{ store, approval }`。
#[tauri::command]
pub fn ai_approvals_show(store: Option<String>, approval_id: String) -> Result<Value, String> {
    let store = open_store(store).map_err(error_json)?;
    let record = store.get(approval_id.trim()).map_err(error_json)?;
    Ok(json!({
        "store": store.path().display().to_string(),
        "approval": record.public_json(),
    }))
}

/// 批准命令：高危记录必须让 `confirm` 与 target 完全一致，由审批库强制校验。
#[tauri::command]
pub fn ai_approvals_approve(
    store: Option<String>,
    approval_id: String,
    operator: Option<String>,
    confirm: Option<String>,
    ttl_secs: Option<u64>,
    reason: Option<String>,
) -> Result<Value, String> {
    let store = open_store(store).map_err(error_json)?;
    let operator = resolve_operator(operator);
    let confirm = confirm.as_deref().map(str::trim);
    let reason = reason.as_deref().map(str::trim).filter(|value| !value.is_empty());
    let outcome = store
        .decide(
            approval_id.trim(),
            Decision::Approve,
            &operator,
            confirm,
            ttl_secs,
            reason,
            Some(AUDIT_CLIENT),
        )
        .map_err(error_json)?;

    let mut result = json!({
        "store": store.path().display().to_string(),
        "approval": outcome.approval.public_json(),
    });
    if let (Some(token), Some(object)) = (outcome.consent_token, result.as_object_mut()) {
        // token 只在这里出现一次；不写日志、不写审批库、不进 Debug。
        object.insert("consent_token".to_owned(), Value::String(token));
    }
    Ok(result)
}

/// 拒绝命令：拒绝原因必填，空串由审批库返回 `INVALID_ARGS`。
#[tauri::command]
pub fn ai_approvals_deny(
    store: Option<String>,
    approval_id: String,
    operator: Option<String>,
    reason: String,
) -> Result<Value, String> {
    let store = open_store(store).map_err(error_json)?;
    let operator = resolve_operator(operator);
    let reason = reason.trim();
    let outcome = store
        .decide(
            approval_id.trim(),
            Decision::Deny,
            &operator,
            None,
            None,
            Some(reason),
            Some(AUDIT_CLIENT),
        )
        .map_err(error_json)?;
    Ok(json!({
        "store": store.path().display().to_string(),
        "approval": outcome.approval.public_json(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use ai_core::approval::NewApproval;
    use ai_core::error::ErrorCode;
    use ai_core::policy::RiskLevel;

    /// 每个测试用独立的临时审批库，避免并行时互相覆盖。
    fn temp_store(label: &str) -> PathBuf {
        let nanos =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|value| value.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir()
            .join(format!("master-ai-approvals-{label}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("approvals.jsonl")
    }

    fn create_record(store: &ApprovalStore, risk: RiskLevel, target: Option<&str>) -> String {
        store
            .create(NewApproval {
                tool: "agent_kill",
                risk,
                args: Map::new(),
                summary: "测试审批".to_owned(),
                agent_id: Some("agent-1".to_owned()),
                target: target.map(str::to_owned),
                operator: "tester",
                session_id: "mcp_test",
                ttl_secs: None,
                client: Some("test"),
            })
            .map(|record| record.approval_id)
            .unwrap_or_default()
    }

    #[test]
    fn limit_matches_cli_contract() {
        assert_eq!(resolve_limit(None).ok(), Some(DEFAULT_LIST_LIMIT));
        assert_eq!(resolve_limit(Some(20)).ok(), Some(20));
        assert_eq!(
            resolve_limit(Some(0)).err().map(|error| error.code),
            Some(ErrorCode::InvalidArgs)
        );
        assert_eq!(
            resolve_limit(Some(MAX_LIST_LIMIT + 1)).err().map(|error| error.code),
            Some(ErrorCode::InvalidArgs)
        );
    }

    #[test]
    fn danger_approval_requires_exact_target() {
        let path = temp_store("danger");
        let store = ApprovalStore::new(&path);
        let id = create_record(&store, RiskLevel::Danger, Some("agent-1"));
        let encoded = ai_approvals_approve(
            Some(path.display().to_string()),
            id.clone(),
            Some("tester".to_owned()),
            Some("agent-2".to_owned()),
            None,
            None,
        )
        .err()
        .unwrap_or_default();
        assert!(encoded.contains("POLICY_DENIED"));
        assert!(
            store
                .get(&id)
                .map(|record| record.status == ai_core::approval::ApprovalStatus::Pending)
                .unwrap_or(false)
        );
        let _ = fs::remove_dir_all(path.parent().unwrap_or(&path));
    }

    #[test]
    fn deny_requires_reason() {
        let path = temp_store("deny");
        let store = ApprovalStore::new(&path);
        let id = create_record(&store, RiskLevel::Confirm, None);
        let encoded = ai_approvals_deny(
            Some(path.display().to_string()),
            id,
            Some("tester".to_owned()),
            "   ".to_owned(),
        )
        .err()
        .unwrap_or_default();
        assert!(encoded.contains("INVALID_ARGS"));
        let _ = fs::remove_dir_all(path.parent().unwrap_or(&path));
    }

    #[test]
    fn approve_returns_one_time_token_but_store_redacts_it() {
        let path = temp_store("token");
        let store = ApprovalStore::new(&path);
        let id = create_record(&store, RiskLevel::Confirm, None);
        let result = ai_approvals_approve(
            Some(path.display().to_string()),
            id.clone(),
            Some("tester".to_owned()),
            None,
            Some(60),
            Some("已核对摘要".to_owned()),
        )
        .unwrap_or_default();
        let token = result["consent_token"].as_str().unwrap_or_default().to_owned();
        assert!(!token.is_empty());
        let raw = fs::read_to_string(&path).unwrap_or_default();
        assert!(!raw.contains(&token));
        assert!(
            store
                .get(&id)
                .map(|record| record.status == ai_core::approval::ApprovalStatus::Approved)
                .unwrap_or(false)
        );
        let _ = fs::remove_dir_all(path.parent().unwrap_or(&path));
    }
}
