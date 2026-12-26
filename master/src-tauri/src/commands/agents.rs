//! agent 域命令：列表、详情、下发、注销。
//!
//! 本层只做前端参数折叠与键名映射，随后直接调用 `Core` 上的强类型 agent
//! Service；注册表查询、任务入队、Demon 线格式全部留在 `smartlink-app` 的
//! dispatch 层，这里不复制任何规则。

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::AgentKillMode;
use smartlink_core::ai::types::ToolError;
use tauri::State;

use super::to_command_error;

/// 强类型结果序列化失败时使用的错误码，与 app 派发层口径一致。
const SERIALIZE_FAILED: &str = "SERIALIZE_FAILED";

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

/// 把强类型 Service 的返回值序列化成前端可读的 JSON。
fn command_json<T: Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value)
        .map_err(|error| to_command_error(ToolError::api(SERIALIZE_FAILED, error.to_string())))
}

/// 会话列表。
///
/// 前端可能仍按旧 REST 的习惯传分页 / 过滤键；本命令忽略它们，
/// 直接返回 `Core::agent_list` 的裸数组（每项 `[AgentRecord, listener, kind]`）。
#[tauri::command]
pub async fn agent_list(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let entries = state.inner().agent_list().await.map_err(to_command_error)?;
    command_json(&entries)
}

/// 会话详情：返回完整 `AgentRecord` 序列化结果。
#[tauri::command]
pub async fn agent_show(state: State<'_, Arc<Core>>, agent_id: String) -> Result<Value, String> {
    let record = state.inner().agent_show(&agent_id).await.map_err(to_command_error)?;
    command_json(&record)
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
    let result = state.inner().agent_kill(&agent_id, mode).await.map_err(to_command_error)?;
    command_json(&result)
}

/// 下发命令。
///
/// 两条路径：
/// 1. 只给命令行 → `Core::agent_exec`，由 core 组装进程执行任务；
/// 2. 同时给了 `commandId` 与任一扩展键（`subCommand` / `arguments` / `args`）→
///    组装完整任务体后走 `Core::agent_task`，用于文件浏览、进程列表等结构化
///    文本命令；原始二进制载荷命令（2590/2600/2610/3000/3010）请走 `agent_send_raw`。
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
    // 空白 commandId 视为未给：前端表单常把空串原样传下来。
    let command_id = command_id.filter(|id| !id.trim().is_empty());
    let has_extended = sub_command.is_some() || arguments.is_some() || args.is_some();
    let core = state.inner();

    if has_extended && let Some(command_id) = command_id.as_deref() {
        let info = Core::build_agent_exec_task_info(
            &agent_id,
            &command,
            command_id,
            sub_command,
            arguments,
            args,
        )
        .map_err(to_command_error)?;
        let result = core.agent_task(info).await.map_err(to_command_error)?;
        return command_json(&result);
    }

    let result = core
        .agent_exec(
            &agent_id,
            &command,
            command_id.as_deref(),
            wait.unwrap_or(false),
            // 0 表示未指定，core 回落到默认 30 秒；显式值按 [1, 300] 秒归一。
            timeout_secs.unwrap_or(0),
        )
        .await
        .map_err(to_command_error)?;
    command_json(&result)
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

    let result = state
        .inner()
        .agent_send_raw(&agent_id, command_id, &command_line, payload)
        .await
        .map_err(to_command_error)?;
    command_json(&result)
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
    let info = Core::parse_agent_task_info(&body).map_err(to_command_error)?;
    let result = state.inner().agent_task(info).await.map_err(to_command_error)?;
    command_json(&result)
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
    let page = state.inner().agent_output(&id, since).await.map_err(to_command_error)?;
    command_json(&page)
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
