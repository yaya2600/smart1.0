//! job 域命令：作业中心页的队列查询。
//!
//! 对应旧 REST 的 `GET /jobs`；单进程之后没有 HTTP 查询串，前端筛选条件
//! 由本层折成 [`CoreCommand::SessionCommand`] 的 `job.list`，真正的过滤、
//! 十六进制归一与分页 clamp 全部留在 `app/src/core/dispatch/jobs.rs`。
//!
//! 本层只做两件事：
//! - 把 Tauri 的 camelCase 入参折叠成 dispatch 读取的 snake_case JSON 键；
//! - 空白过滤串不落键，避免空串被当成有效的 LIKE 条件把结果收窄成全空。
//!
//! 不直接读数据库，也不复制队列排序规则，保证页面与 AI 工具看到同一份结果。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::State;

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：分页列出全部 agent 的待执行队列。
const SESSION_JOB_LIST: &str = "job.list";

/// 作业中心列表：支持 Agent / request id / 操作者 / 命令关键字 / 任务号 /
/// 命令号过滤与分页。
///
/// 所有过滤参数都是可选的；缺省表示不过滤，`limit` / `offset` 缺省时由 core
/// 用默认页大小与 0 偏移。agent / request 过滤值必须是十六进制，非法值由
/// dispatch 返回 `INVALID_ARGS`，前端会把它显示成一条红色提示。
#[tauri::command]
// Tauri 命令的入参由前端字段一一映射，拆结构体会让 camelCase 绑定失效，保持平铺。
#[allow(clippy::too_many_arguments)]
pub async fn job_list(
    state: State<'_, Arc<Core>>,
    agent_id: Option<String>,
    request_id: Option<String>,
    operator: Option<String>,
    command: Option<String>,
    task_id: Option<String>,
    command_id: Option<u32>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Value, String> {
    let params =
        list_params(agent_id, request_id, operator, command, task_id, command_id, limit, offset);
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(session_command(SESSION_JOB_LIST, params)).await.map_err(to_command_error)
}

/// 折出 `job.list` 的参数对象。
///
/// 文本过滤先 trim：空白串视为未指定，不落键。键名固定 snake_case，
/// 与 dispatch 侧读取的键逐字对应；写成 camelCase 会静默失效。
/// 分页与命令号以 JSON 数字落键，不接受字符串，避免类型在传输中漂移。
#[allow(clippy::too_many_arguments)]
fn list_params(
    agent_id: Option<String>,
    request_id: Option<String>,
    operator: Option<String>,
    command: Option<String>,
    task_id: Option<String>,
    command_id: Option<u32>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Map<String, Value> {
    let mut params = Map::new();
    if let Some(agent_id) = trim_filter(agent_id) {
        params.insert("agent_id".to_owned(), Value::String(agent_id));
    }
    if let Some(request_id) = trim_filter(request_id) {
        params.insert("request_id".to_owned(), Value::String(request_id));
    }
    if let Some(operator) = trim_filter(operator) {
        params.insert("operator".to_owned(), Value::String(operator));
    }
    if let Some(command) = trim_filter(command) {
        params.insert("command".to_owned(), Value::String(command));
    }
    if let Some(task_id) = trim_filter(task_id) {
        params.insert("task_id".to_owned(), Value::String(task_id));
    }
    if let Some(command_id) = command_id {
        params.insert("command_id".to_owned(), Value::from(command_id));
    }
    if let Some(limit) = limit {
        params.insert("limit".to_owned(), Value::from(limit));
    }
    if let Some(offset) = offset {
        params.insert("offset".to_owned(), Value::from(offset));
    }
    params
}

/// 过滤串归一：trim 后为空返回 `None`，否则返回去掉首尾空白的值。
fn trim_filter(value: Option<String>) -> Option<String> {
    value.map(|raw| raw.trim().to_owned()).filter(|trimmed| !trimmed.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全部缺省时参数对象必须为空：core 会用默认页大小与 0 偏移。
    #[test]
    fn list_params_skip_absent_optionals() {
        let params = list_params(None, None, None, None, None, None, None, None);
        assert!(params.is_empty());
    }

    /// 空白过滤串必须丢弃；正常值原样保留且键名为 snake_case。
    #[test]
    fn list_params_drop_blank_filters_and_keep_snake_case() {
        let blank = list_params(
            Some("  ".to_owned()),
            Some("\t".to_owned()),
            Some("\n".to_owned()),
            Some(" ".to_owned()),
            Some("".to_owned()),
            None,
            None,
            None,
        );
        assert!(blank.is_empty());

        let params = list_params(
            Some(" 2a ".to_owned()),
            Some("0x2A".to_owned()),
            Some(" local ".to_owned()),
            Some(" ls ".to_owned()),
            Some(" 0000002A ".to_owned()),
            None,
            None,
            None,
        );
        assert_eq!(params.get("agent_id").and_then(Value::as_str), Some("2a"));
        assert_eq!(params.get("request_id").and_then(Value::as_str), Some("0x2A"));
        assert_eq!(params.get("operator").and_then(Value::as_str), Some("local"));
        assert_eq!(params.get("command").and_then(Value::as_str), Some("ls"));
        assert_eq!(params.get("task_id").and_then(Value::as_str), Some("0000002A"));
        // dispatch 只读 snake_case；camelCase 键名会静默失效。
        assert!(!params.contains_key("agentId"));
        assert!(!params.contains_key("requestId"));
        assert!(!params.contains_key("taskId"));
        assert!(!params.contains_key("commandId"));
    }

    /// 命令号与分页以 JSON 数字落键。
    #[test]
    fn list_params_keep_numbers_as_numbers() {
        let params = list_params(None, None, None, None, None, Some(1024), Some(50), Some(100));
        assert_eq!(params.get("command_id").and_then(Value::as_u64), Some(1024));
        assert_eq!(params.get("limit").and_then(Value::as_u64), Some(50));
        assert_eq!(params.get("offset").and_then(Value::as_u64), Some(100));
        assert!(!params.contains_key("commandId"));
    }
}
