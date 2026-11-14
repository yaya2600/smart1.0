//! listener 域命令：列表、新建、启停。
//!
//! 命令签名与前端 `master/src/lib/commands.ts` / `listenerActions.ts` 锁定：
//! - `listener_list` 无参数，返回 listener 摘要数组；
//! - `listener_create` 入参 `{ config }`，`config` 是完整 `ListenerConfig`
//!   （`{ protocol, config: {...} }`）；
//! - `listener_toggle` 入参 `{ listenerId, active }`。
//!
//! 本层只把参数折叠成 `CoreCommand::SessionCommand`，名称校验、启动绑定、
//! TLS 加载全部留在 `smartlink-app` 的 dispatch 层，避免命令层复制规则。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::CoreCommand;
use smartlink_core::ai::types::ToolError;
use tauri::State;

use super::{dispatcher, to_command_error};

/// 会话命令名：列出全部 listener。
const SESSION_LISTENER_LIST: &str = "listener.list";
/// 会话命令名：新建 listener；参数本身就是完整 `ListenerConfig`。
const SESSION_LISTENER_CREATE: &str = "listener.create";
/// 会话命令名：启动 listener。
const SESSION_LISTENER_START: &str = "listener.start";
/// 会话命令名：停止 listener。
const SESSION_LISTENER_STOP: &str = "listener.stop";

/// listener 列表。
///
/// 前端可能仍按旧 REST 习惯传分页 / 过滤键；本命令不接受参数，直接返回
/// dispatch 层的裸数组（每项为 `ListenerSummary` 序列化结果）。
#[tauri::command]
pub async fn listener_list(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_LISTENER_LIST, Map::new());
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 新建 listener。
///
/// 前端把配置包在 `config` 键里传入（`listenerCreate({ config })`）；
/// 而 dispatch 层的 `listener.create` 要求 params 本身就是 `ListenerConfig`，
/// 所以这里必须先拆包再转发，不能把外层对象原样传下去。
#[tauri::command]
pub async fn listener_create(state: State<'_, Arc<Core>>, config: Value) -> Result<Value, String> {
    let params = create_params(config).map_err(to_command_error)?;
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_LISTENER_CREATE, params);
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 启动或停止 listener。
///
/// `active == true` 走 `listener.start`，否则走 `listener.stop`；
/// dispatch 层的这两个命令都只认 `name`，所以把 `listenerId` 映射成 `name`。
/// 界面当前传的是监听器名字，未来若改传真实 id，由 dispatch 层按名字/ID
/// 解析的口径处理，本层不做二次猜测。
#[tauri::command]
pub async fn listener_toggle(
    state: State<'_, Arc<Core>>,
    listener_id: String,
    active: bool,
) -> Result<Value, String> {
    let (command_name, params) = toggle_request(&listener_id, active).map_err(to_command_error)?;
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(session_command(command_name, params)).await.map_err(to_command_error)
}

/// 组装一条会话命令；参数统一放在 JSON 对象里。
fn session_command(name: &str, params: Map<String, Value>) -> CoreCommand {
    CoreCommand::SessionCommand { command: name.to_owned(), params: Value::Object(params) }
}

/// 校验并取出 `listener_create` 的配置体。
///
/// Tauri 已在缺键时拦截，这里补一层“必须是对象”的检查：前端误传 `null`
/// 或字符串时，直接给出参数错误，而不是把 serde 的反序列化细节抛给用户。
fn create_params(config: Value) -> Result<Map<String, Value>, ToolError> {
    match config {
        Value::Object(map) if !map.is_empty() => Ok(map),
        Value::Object(_) => Err(ToolError::invalid("listener_create 的 config 不能为空对象")),
        _ => Err(ToolError::invalid("listener_create 的 config 必须是 JSON 对象")),
    }
}

/// 把启停请求折成 `(会话命令名, 参数)`；空白 id 直接拒绝。
///
/// 单独抽成纯函数，便于单测固定「active ↔ start/stop」的映射关系，
/// 不必启动 Core 或 Tauri 运行时。
fn toggle_request(
    listener_id: &str,
    active: bool,
) -> Result<(&'static str, Map<String, Value>), ToolError> {
    let name = listener_id.trim();
    if name.is_empty() {
        return Err(ToolError::invalid("listener_toggle 的 listenerId 不能为空"));
    }
    let mut params = Map::new();
    params.insert("name".to_owned(), Value::String(name.to_owned()));
    let command = if active { SESSION_LISTENER_START } else { SESSION_LISTENER_STOP };
    Ok((command, params))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_active_maps_to_start() {
        let (command, params) = toggle_request("edge", true).expect("应通过校验");
        assert_eq!(command, SESSION_LISTENER_START);
        assert_eq!(params.get("name").and_then(Value::as_str), Some("edge"));
    }

    #[test]
    fn toggle_inactive_maps_to_stop() {
        let (command, _params) = toggle_request("edge", false).expect("应通过校验");
        assert_eq!(command, SESSION_LISTENER_STOP);
    }

    #[test]
    fn toggle_trims_name_and_rejects_blank() {
        // 前端表单常把空格原样带下来：trim 后仍非空就继续，纯空白才报错。
        let (_command, params) = toggle_request("  edge  ", true).expect("应通过校验");
        assert_eq!(params.get("name").and_then(Value::as_str), Some("edge"));
        assert!(toggle_request("   ", true).is_err());
    }

    #[test]
    fn create_requires_non_empty_object() {
        assert!(create_params(Value::Object(Map::new())).is_err());
        assert!(create_params(Value::Null).is_err());
        assert!(create_params(Value::String("{}".to_owned())).is_err());
        let mut map = Map::new();
        map.insert("protocol".to_owned(), Value::String("http".to_owned()));
        assert!(create_params(Value::Object(map)).is_ok());
    }
}
