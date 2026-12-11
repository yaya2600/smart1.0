//! agent 域命令：列表、详情、下发、注销。
//!
//! 本层只做参数折叠：Tauri 的 camelCase 入参 → [`CoreCommand`]，
//! 再把 [`ToolError`] 转成前端可读字符串。注册表查询、任务入队、
//! Demon 线格式全部由 `smartlink-app` 的 dispatch 层负责，这里不复制规则。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::{AgentKillMode, CoreCommand};
use smartlink_core::ai::types::ToolError;
use tauri::State;

use super::{dispatcher, to_command_error};

/// 会话命令名：把完整任务体原样入队（保留 Command / SubCommand / Arguments）。
const SESSION_AGENT_TASK: &str = "agent.task";

/// 会话命令名：按游标读取 agent 已落库的输出。
const SESSION_AGENT_OUTPUT: &str = "agent.output";

/// `agent.output` 的 agent 标识参数名。
const OUTPUT_KEY_ID: &str = "id";

/// `agent.output` 的增量游标参数名；缺省表示从头全量读取。
const OUTPUT_KEY_SINCE: &str = "since";

/// 任务体字段：agent 的 8 位大写十六进制 ID。
const TASK_KEY_DEMON_ID: &str = "DemonID";
/// 任务体字段：Demon 命令 ID 的十进制字符串。
const TASK_KEY_COMMAND_ID: &str = "CommandID";
/// 任务体字段：命令行回显文本。
const TASK_KEY_COMMAND_LINE: &str = "CommandLine";
/// 任务体字段：子命令名（例如 `create`）。
const TASK_KEY_SUB_COMMAND: &str = "SubCommand";
/// 任务体字段：结构化参数（JSON 字符串，按命令类型解释）。
const TASK_KEY_ARGUMENTS: &str = "Arguments";
/// 任务体字段：proc create 的参数键，落在 `AgentTaskInfo::extra` 里。
const TASK_KEY_ARGS: &str = "Args";

/// 原始二进制命令请求头：目标 agent ID（8 位十六进制）。
const HEADER_AGENT_ID: &str = "x-agent-id";
/// 原始二进制命令请求头：命令号（十进制 u32，如 2590/2600/2610/3000/3010）。
const HEADER_COMMAND_ID: &str = "x-command-id";
/// 原始二进制命令请求头：展示命令行（UTF-8 百分号编码，可选）。
const HEADER_COMMAND_LINE: &str = "x-command-line";

/// 注销模式字符串：优雅终止。
const KILL_MODE_GRACEFUL: &str = "graceful";
/// 注销模式字符串：下命令后立即删记录。
const KILL_MODE_FORCE: &str = "force";
/// 注销模式字符串：不下命令，只删记录（离线收尸）。
const KILL_MODE_DEREGISTER: &str = "deregister";

/// 会话列表。
///
/// 前端可能仍按旧 REST 的习惯传分页 / 过滤键；本命令忽略它们，
/// 直接返回 dispatch 层的裸数组（每项 `[AgentRecord, listener, kind]`）。
#[tauri::command]
pub async fn agent_list(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(CoreCommand::AgentList).await.map_err(to_command_error)
}

/// 会话详情：返回完整 `AgentRecord` 序列化结果。
#[tauri::command]
pub async fn agent_show(state: State<'_, Arc<Core>>, agent_id: String) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(CoreCommand::AgentShow { agent_id }).await.map_err(to_command_error)
}

/// 注销会话。
///
/// `mode` 显式给出时优先；否则按 `force` 决定优雅终止还是立即删除。
/// 不给任何参数时保持旧默认：优雅终止。
#[tauri::command]
pub async fn agent_kill(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    mode: Option<String>,
    force: Option<bool>,
) -> Result<Value, String> {
    let mode = parse_kill_mode(mode.as_deref(), force).map_err(to_command_error)?;
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(CoreCommand::AgentKill { agent_id, mode }).await.map_err(to_command_error)
}

/// 下发命令。
///
/// 两条路径：
/// 1. 只给命令行 → [`CoreCommand::AgentExec`]，由 core 组装进程执行任务；
/// 2. 同时给了 `commandId` 与任一扩展键（`subCommand` / `arguments` / `args`）→
///    走 `agent.task` 会话命令，用于文件浏览、进程列表等结构化文本命令；
///    原始二进制载荷命令（2590/2600/2610/3000/3010）请走 `agent_send_raw`。
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn agent_exec(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    command: String,
    command_id: Option<String>,
    wait: Option<bool>,
    timeout_secs: Option<u64>,
    sub_command: Option<String>,
    arguments: Option<Value>,
    args: Option<Value>,
) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    // 空白 commandId 视为未给：前端表单常把空串原样传下来。
    let command_id = command_id.filter(|id| !id.trim().is_empty());
    let has_extended = sub_command.is_some() || arguments.is_some() || args.is_some();

    if has_extended && let Some(command_id) = command_id.as_deref() {
        let mut body = Map::new();
        body.insert(TASK_KEY_DEMON_ID.to_owned(), Value::String(agent_id));
        body.insert(TASK_KEY_COMMAND_ID.to_owned(), Value::String(command_id.to_owned()));
        body.insert(TASK_KEY_COMMAND_LINE.to_owned(), Value::String(command));
        if let Some(value) = sub_command {
            body.insert(TASK_KEY_SUB_COMMAND.to_owned(), Value::String(value));
        }
        if let Some(value) = arguments {
            body.insert(TASK_KEY_ARGUMENTS.to_owned(), value);
        }
        if let Some(value) = args {
            body.insert(TASK_KEY_ARGS.to_owned(), value);
        }
        let command = CoreCommand::SessionCommand {
            command: SESSION_AGENT_TASK.to_owned(),
            params: Value::Object(body),
        };
        return dispatch.dispatch(command).await.map_err(to_command_error);
    }

    let command = CoreCommand::AgentExec {
        agent_id,
        command,
        command_id,
        wait: wait.unwrap_or(false),
        // 0 表示未指定，core 回落到默认 30 秒；显式值按 [1, 300] 秒归一。
        timeout_secs: timeout_secs.unwrap_or(0),
    };
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 下发原始二进制载荷命令（Tauri 2 `ipc::Request` 原始体，零 Base64）。
///
/// 供 2590（屏幕流）、2600（键鼠输入）、2610（剪贴板）、3000（自启）、3010（卸载）
/// 直接传 `Uint8Array` / `ArrayBuffer`。
#[tauri::command]
pub async fn agent_send_raw(
    state: State<'_, Arc<Core>>,
    request: tauri::ipc::Request<'_>,
) -> Result<Value, String> {
    let headers = request.headers();
    let agent_id = super::required_header_str(headers, HEADER_AGENT_ID)?.trim().to_owned();
    let command_id_u64 = super::parse_header_u64(headers, HEADER_COMMAND_ID)?;
    let command_id = u32::try_from(command_id_u64)
        .map_err(|_| format!("INVALID_ARGS: 命令号超出 u32 范围：{command_id_u64}"))?;
    let command_line = match headers.get(HEADER_COMMAND_LINE) {
        Some(value) => {
            let text = value.to_str().map_err(|error| {
                format!("INVALID_ARGS: 请求头 {HEADER_COMMAND_LINE} 非法：{error}")
            })?;
            super::percent_decode_utf8(text)?
        }
        None => String::new(),
    };
    let payload = match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => bytes.clone(),
        tauri::ipc::InvokeBody::Json(_) => {
            return Err("INVALID_ARGS: agent_send_raw 只接受原始二进制请求体".to_owned());
        }
    };

    state
        .enqueue_raw_agent_command(&agent_id, command_id, &command_line, payload)
        .await
        .map_err(to_command_error)
}

/// 下发完整任务体。
///
/// 与 `agent_exec` 的区别：这里不推导、不裁剪任何字段，调用方给什么就入队
/// 什么。截图、上传下载、文件浏览这类只带 `CommandID` 或额外扩展键的任务
/// 必须走这条命令，否则会被 `agent_exec` 误判成 shell 命令行。
#[tauri::command]
pub async fn agent_task(state: State<'_, Arc<Core>>, body: Value) -> Result<Value, String> {
    if !body.is_object() {
        return Err(to_command_error(ToolError::invalid("agent_task 的 body 必须是 JSON 对象")));
    }
    let command =
        CoreCommand::SessionCommand { command: SESSION_AGENT_TASK.to_owned(), params: body };
    dispatcher(state.inner()).dispatch(command).await.map_err(to_command_error)
}

/// 按游标读取 agent 输出。
///
/// `since` 只取行号大于该值的条目；不传表示全量读取。返回结构与旧 REST
/// 的 `{ total, entries }` 一致，前端轮询逻辑无需改动。
#[tauri::command]
pub async fn agent_output(
    state: State<'_, Arc<Core>>,
    id: String,
    since: Option<i64>,
) -> Result<Value, String> {
    let mut params = Map::new();
    params.insert(OUTPUT_KEY_ID.to_owned(), Value::String(id));
    if let Some(since) = since {
        params.insert(OUTPUT_KEY_SINCE.to_owned(), Value::Number(since.into()));
    }
    let command = CoreCommand::SessionCommand {
        command: SESSION_AGENT_OUTPUT.to_owned(),
        params: Value::Object(params),
    };
    dispatcher(state.inner()).dispatch(command).await.map_err(to_command_error)
}

/// 解析注销模式：显式 `mode` 优先，其次 `force`，都没有时优雅终止。
fn parse_kill_mode(mode: Option<&str>, force: Option<bool>) -> Result<AgentKillMode, ToolError> {
    let Some(mode) = mode.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(if force.unwrap_or(false) {
            AgentKillMode::Force
        } else {
            AgentKillMode::Graceful
        });
    };
    match mode.to_ascii_lowercase().as_str() {
        KILL_MODE_GRACEFUL => Ok(AgentKillMode::Graceful),
        KILL_MODE_FORCE => Ok(AgentKillMode::Force),
        KILL_MODE_DEREGISTER => Ok(AgentKillMode::Deregister),
        _ => Err(ToolError::invalid(format!(
            "agent_kill 不认识的 mode：{mode}（可用 graceful / force / deregister）"
        ))),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_mode_beats_force_flag() {
        // 显式 mode 优先：即使 force=true，写 graceful 也按优雅终止执行。
        assert!(matches!(
            parse_kill_mode(Some("graceful"), Some(true)),
            Ok(AgentKillMode::Graceful)
        ));
        assert!(matches!(parse_kill_mode(Some("force"), Some(false)), Ok(AgentKillMode::Force)));
        assert!(matches!(parse_kill_mode(Some("deregister"), None), Ok(AgentKillMode::Deregister)));
    }

    #[test]
    fn mode_is_case_insensitive_and_trimmed() {
        assert!(matches!(parse_kill_mode(Some("  FORCE  "), None), Ok(AgentKillMode::Force)));
    }

    #[test]
    fn blank_mode_falls_back_to_force_flag() {
        // 前端表单常把空串传下来：空串等同未给，交给 force 决定。
        assert!(matches!(parse_kill_mode(Some("   "), Some(true)), Ok(AgentKillMode::Force)));
        assert!(matches!(parse_kill_mode(None, None), Ok(AgentKillMode::Graceful)));
    }

    #[test]
    fn unknown_mode_is_rejected() {
        assert!(parse_kill_mode(Some("panic"), None).is_err());
    }
}
