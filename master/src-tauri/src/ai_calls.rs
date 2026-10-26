//! master 的「AI 运行面板」后端：读取本机调用记录与外置结果。
//!
//! 这一层完全只读：
//! - 调用记录库与 `red-cell-mcp` 共用同一份 JSONL，面板只做最近 N 条查询；
//! - 结果句柄必须通过 `ai-core` 的 `ResultStore::read` 校验，
//!   任何本地路径（`../`、绝对路径）都会被拒绝；
//! - 写工具总开关读取 `RC_AI_WRITE_TOOLS`，前端据此隐藏写操作记录。
//!
//! 面板不提供任何会改状态的命令；审批仍走 `ai_approvals_*`。

use std::path::PathBuf;

use ai_core::call_log::{CallLogStore, DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT};
use ai_core::error::ToolError;
use ai_core::policy;
use ai_core::result::{MAX_PAGE_BYTES, ReadMode, ResultStore};
use serde_json::{Value, json};

/// 结果读取的默认模式：按行分页，界面直接显示时不会出现半行。
const DEFAULT_READ_MODE: &str = "lines";

/// 把前端传来的可选路径解析成调用记录库；空值回落到环境变量/默认目录。
fn open_store(path: Option<String>) -> Result<CallLogStore, ToolError> {
    match path.map(|value| value.trim().to_owned()) {
        Some(value) if !value.is_empty() => Ok(CallLogStore::new(PathBuf::from(value))),
        _ => Ok(CallLogStore::from_env()),
    }
}

/// 列表条数校验：缺省 20（产品要求「最近 20 条」），上限 200。
fn resolve_limit(limit: Option<usize>) -> Result<usize, ToolError> {
    let limit = limit.unwrap_or(DEFAULT_LIST_LIMIT);
    if limit == 0 || limit > MAX_LIST_LIMIT {
        return Err(ToolError::invalid_args(format!(
            "调用记录条数必须在 1..={MAX_LIST_LIMIT} 之间，收到 {limit}"
        )));
    }
    Ok(limit)
}

/// 结果分页大小校验：缺省一页 16 KiB，不允许 0 或超过上限。
fn resolve_page_limit(limit: Option<u64>) -> Result<u64, ToolError> {
    let limit = limit.unwrap_or(MAX_PAGE_BYTES);
    if limit == 0 || limit > MAX_PAGE_BYTES {
        return Err(ToolError::invalid_args(format!(
            "结果分页大小必须在 1..={MAX_PAGE_BYTES} 字节之间，收到 {limit}"
        )));
    }
    Ok(limit)
}

/// 统一错误信封：前端按 `code` 分支，而不是解析中文说明。
fn error_json(error: ToolError) -> String {
    error.to_json().to_string()
}

/// 最近调用列表：`{ store, total, items }`，`items` 最新在前。
#[tauri::command]
pub fn ai_calls_list(store: Option<String>, limit: Option<usize>) -> Result<Value, String> {
    let store = open_store(store).map_err(error_json)?;
    let limit = resolve_limit(limit).map_err(error_json)?;
    let records = store.list(limit).map_err(error_json)?;
    let total = records.len();
    let items = serde_json::to_value(&records).map_err(|error| {
        error_json(ToolError::server_error(format!("序列化调用记录失败：{error}")))
    })?;
    Ok(json!({
        "store": store.path().display().to_string(),
        "total": total,
        "items": items,
    }))
}

/// 按句柄分页读取外置结果。
///
/// 句柄前缀、路径校验、UTF-8 边界与分页上限全部由 `ResultStore::read` 执行；
/// 本命令只做参数整形，绝不把 `handle` 当本地路径使用。
#[tauri::command]
pub fn ai_result_read(
    handle: String,
    offset: Option<u64>,
    limit: Option<u64>,
    mode: Option<String>,
    operator: Option<String>,
) -> Result<Value, String> {
    let store = ResultStore::from_env();
    let limit = resolve_page_limit(limit).map_err(error_json)?;
    let offset = offset.unwrap_or(0);
    let mode = mode.as_deref().unwrap_or(DEFAULT_READ_MODE);
    let mode = ReadMode::parse(mode).map_err(error_json)?;
    let operator = operator
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(ai_core::approval::operator_from_env);
    tracing::info!(
        handle = %handle,
        offset,
        limit,
        mode = mode.as_str(),
        operator = %operator,
        "面板读取外置结果"
    );
    let page = store.read(handle.trim(), offset, limit, mode, &operator).map_err(error_json)?;
    Ok(json!({
        "handle": handle.trim(),
        "content": page.content,
        "offset": page.offset,
        "next_offset": page.next_offset,
        "eof": page.eof,
        "total_bytes": page.total_bytes,
        "sha256": page.sha256,
        "mode": page.mode,
    }))
}

/// 面板配置：`{ write_tools }`。
///
/// 与 `red-cell-mcp` 读同一个 `RC_AI_WRITE_TOOLS`；两个进程需各自设置。
#[tauri::command]
pub fn ai_config() -> Result<Value, String> {
    let write_tools = policy::write_tools_enabled();
    tracing::info!(write_tools, "面板读取写工具总开关");
    Ok(json!({ "write_tools": write_tools }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_core::call_log::{CallStatus, NewCall};
    use ai_core::error::ErrorCode;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// 每个测试用独立的临时目录，避免并行时互相覆盖。
    fn temp_path(label: &str) -> PathBuf {
        let nanos =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|value| value.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir()
            .join(format!("master-ai-calls-{label}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("calls.jsonl")
    }

    #[test]
    fn limit_matches_panel_contract() {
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
    fn page_limit_matches_result_contract() {
        assert_eq!(resolve_page_limit(None).ok(), Some(MAX_PAGE_BYTES));
        assert_eq!(resolve_page_limit(Some(1)).ok(), Some(1));
        assert_eq!(
            resolve_page_limit(Some(0)).err().map(|error| error.code),
            Some(ErrorCode::InvalidArgs)
        );
        assert_eq!(
            resolve_page_limit(Some(MAX_PAGE_BYTES + 1)).err().map(|error| error.code),
            Some(ErrorCode::InvalidArgs)
        );
    }

    #[test]
    fn list_command_returns_newest_first_without_payloads() {
        let path = temp_path("list");
        let store = CallLogStore::new(&path);
        for tool in ["agent_list", "agent_exec"] {
            store
                .record(NewCall {
                    tool,
                    agent_id: Some("agent-1"),
                    target: "agent-1",
                    risk: "read",
                    write: false,
                    status: CallStatus::Ok,
                    error_code: None,
                    duration_ms: 5,
                    result_handle: None,
                    truncated: false,
                    operator: "tester",
                    session_id: "mcp_test",
                })
                .expect("写入测试记录");
        }

        let result = ai_calls_list(Some(path.display().to_string()), Some(20)).expect("读取列表");
        assert_eq!(result["total"], 2);
        assert_eq!(result["items"][0]["tool"], "agent_exec");
        assert_eq!(result["items"][0]["status"], "ok");
        assert!(result["items"][0].get("arguments").is_none());
        assert!(result["items"][0].get("output").is_none());
        let _ = fs::remove_dir_all(path.parent().unwrap_or(&path));
    }

    #[test]
    fn result_read_rejects_local_paths_before_touching_disk() {
        let encoded = ai_result_read(
            "../../etc/passwd".to_owned(),
            Some(0),
            Some(64),
            Some("bytes".to_owned()),
            Some("tester".to_owned()),
        )
        .err()
        .unwrap_or_default();
        assert!(encoded.contains("INVALID_ARGS"));
        assert!(encoded.contains("rc://result/"));
    }

    #[test]
    fn config_reports_write_tool_switch() {
        let value = ai_config().expect("读取配置");
        assert!(value["write_tools"].is_boolean());
    }
}
