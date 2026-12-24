//! listener 域命令：列表、新建、启停。
//!
//! 命令签名与前端 `master/src/lib/commands.ts` / `listenerActions.ts` 锁定：
//! - `listener_list` 无参数，返回 listener 摘要数组；
//! - `listener_create` 入参 `{ config }`，`config` 是完整 `ListenerConfig`
//!   （`{ protocol, config: {...} }`）；
//! - `listener_toggle` 入参 `{ listenerId, active }`；
//! - `listener_update` 入参 `{ listenerId, config }`，`config` 形如
//!   `{ protocol, config: {...} }`，转发前压平成 `{ name, protocol, config }`；
//! - `listener_delete` 入参 `{ listenerId }`；
//! - `listener_reload_tls` 入参 `{ listenerId, certPem, keyPem }`。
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
/// 会话命令名：整体替换 listener 配置；配置真变化时旧 payload 构建记录会被标过期。
const SESSION_LISTENER_UPDATE: &str = "listener.update";
/// 会话命令名：删除 listener；运行中的由 manager 先停再删。
const SESSION_LISTENER_DELETE: &str = "listener.delete";
/// 会话命令名：热加载运行中 HTTPS listener 的证书链与私钥。
const SESSION_LISTENER_RELOAD_TLS: &str = "listener.reload_tls";
/// 会话命令名：导出 HTTPS listener 的 PEM 证书正文与默认文件名。
const SESSION_LISTENER_EXPORT_TLS_CERT: &str = "listener.export_tls_cert";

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

/// 整体替换 listener 配置。
///
/// 前端把 Core 的完整配置体放在 `config` 键里（`{ protocol, config: {...} }`），
/// 而 dispatch 层的 `listener.update` 要求 `{ name, protocol, config }` 平铺；
/// 本层负责把 `listenerId` 映射成 `name` 并重新组包。
#[tauri::command]
pub async fn listener_update(
    state: State<'_, Arc<Core>>,
    listener_id: String,
    config: Value,
) -> Result<Value, String> {
    let params = update_params(&listener_id, config).map_err(to_command_error)?;
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_LISTENER_UPDATE, params))
        .await
        .map_err(to_command_error)
}

/// 删除 listener。
///
/// dispatch 层的 `listener.delete` 只认 `name`；运行中的监听器由
/// `ListenerManager` 先停掉监听 socket 再删库，本层不重复处理生命周期。
#[tauri::command]
pub async fn listener_delete(
    state: State<'_, Arc<Core>>,
    listener_id: String,
) -> Result<Value, String> {
    let params = delete_params(&listener_id).map_err(to_command_error)?;
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_LISTENER_DELETE, params))
        .await
        .map_err(to_command_error)
}

/// 热加载运行中 HTTPS listener 的证书。
///
/// 证书链与私钥都以 PEM 文本透传；解析、配对、过期校验全部在传输层完成。
/// 本层只做 camelCase → snake_case 的键名映射和空白校验。
#[tauri::command]
pub async fn listener_reload_tls(
    state: State<'_, Arc<Core>>,
    listener_id: String,
    cert_pem: String,
    key_pem: String,
) -> Result<Value, String> {
    let params = reload_tls_params(&listener_id, &cert_pem, &key_pem).map_err(to_command_error)?;
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_LISTENER_RELOAD_TLS, params))
        .await
        .map_err(to_command_error)
}

/// 打开系统文件选择框挑选 HTTPS 监听器的 PEM 证书或私钥文件。
///
/// `kind` 取 `"cert"` 或 `"key"`；用户取消选择时返回 `Ok(None)`。
#[tauri::command]
pub async fn listener_pick_tls_file(kind: String) -> Result<Option<String>, String> {
    let (title, filter_name, extensions): (&str, &str, &[&str]) = match kind.trim() {
        "cert" => {
            ("选择 TLS 服务器证书 (PEM)", "证书文件 (*.crt, *.pem, *.cer)", &["crt", "pem", "cer"])
        }
        "key" => ("选择 TLS 私钥文件 (PEM)", "私钥文件 (*.key, *.pem)", &["key", "pem"]),
        other => {
            return Err(format!("INVALID_ARGS: listener_pick_tls_file 不支持的 kind `{other}`"));
        }
    };

    let picked = rfd::AsyncFileDialog::new()
        .set_title(title)
        .add_filter(filter_name, extensions)
        .add_filter("所有文件", &["*"])
        .pick_file()
        .await;

    Ok(picked.map(|handle| handle.path().display().to_string()))
}

/// 一键导出指定 HTTPS 监听器的 PEM 证书到本地文件（弹出系统另存为对话框）。
///
/// 返回 `{ saved: true, path }` 或 `{ saved: false }`（用户取消）。
#[tauri::command]
pub async fn listener_export_tls_cert(
    state: State<'_, Arc<Core>>,
    listener_id: String,
) -> Result<Value, String> {
    let params =
        listener_name_param(&listener_id, "listener_export_tls_cert").map_err(to_command_error)?;
    let dispatch = dispatcher(state.inner());
    let exported = dispatch
        .dispatch(session_command(SESSION_LISTENER_EXPORT_TLS_CERT, params))
        .await
        .map_err(to_command_error)?;

    let cert_pem = exported
        .get("cert_pem")
        .and_then(Value::as_str)
        .ok_or_else(|| "EXPORT_FAILED: 后端未返回证书 PEM 正文".to_owned())?;
    let default_name = exported.get("filename").and_then(Value::as_str).unwrap_or("listener.crt");

    let target = rfd::AsyncFileDialog::new()
        .set_title("导出监听器 TLS 证书 (PEM)")
        .set_file_name(default_name)
        .add_filter("PEM 证书 (*.crt, *.pem)", &["crt", "pem"])
        .add_filter("所有文件", &["*"])
        .save_file()
        .await;

    let Some(handle) = target else {
        return Ok(serde_json::json!({ "saved": false }));
    };

    let path = handle.path().to_path_buf();
    std::fs::write(&path, cert_pem.as_bytes())
        .map_err(|error| format!("EXPORT_FAILED: 写入证书文件失败：{error}"))?;
    Ok(serde_json::json!({
        "saved": true,
        "path": path.display().to_string(),
    }))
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
    let params = listener_name_param(listener_id, "listener_toggle")?;
    let command = if active { SESSION_LISTENER_START } else { SESSION_LISTENER_STOP };
    Ok((command, params))
}

/// 校验 listener 名并写入参数表。`listenerId` ↔ `name` 的映射只保留在这一处，
/// 三个写命令和启停共用同一套 trim / 空白拒绝规则。
fn listener_name_param(listener_id: &str, command: &str) -> Result<Map<String, Value>, ToolError> {
    let name = listener_id.trim();
    if name.is_empty() {
        return Err(ToolError::invalid(format!("{command} 的 listenerId 不能为空")));
    }
    let mut params = Map::new();
    params.insert("name".to_owned(), Value::String(name.to_owned()));
    Ok(params)
}

/// 组装 `listener_update` 的参数：`{ name, protocol, config }`。
///
/// 只透传 dispatch 认识的三个键；前端混进来的视图字段（行 key、展示名等）
/// 一律丢弃，避免污染 Core 侧的配置反序列化。
fn update_params(listener_id: &str, config: Value) -> Result<Map<String, Value>, ToolError> {
    let mut params = listener_name_param(listener_id, "listener_update")?;
    let Value::Object(mut packed) = config else {
        return Err(ToolError::invalid("listener_update 的 config 必须是 JSON 对象"));
    };
    let protocol = packed
        .remove("protocol")
        .ok_or_else(|| ToolError::invalid("listener_update 的 config 缺少 protocol"))?;
    if !protocol.is_string() {
        return Err(ToolError::invalid("listener_update 的 protocol 必须是字符串"));
    }
    let inner = packed
        .remove("config")
        .ok_or_else(|| ToolError::invalid("listener_update 的 config 缺少内层 config"))?;
    if !inner.is_object() {
        return Err(ToolError::invalid("listener_update 的内层 config 必须是 JSON 对象"));
    }
    params.insert("protocol".to_owned(), protocol);
    params.insert("config".to_owned(), inner);
    Ok(params)
}

/// 组装 `listener_delete` 的参数：只带 `name`。
fn delete_params(listener_id: &str) -> Result<Map<String, Value>, ToolError> {
    listener_name_param(listener_id, "listener_delete")
}

/// 组装 `listener_reload_tls` 的参数：`{ name, cert_pem, key_pem }`。
///
/// PEM 文本按原样透传（保留换行），只拒绝纯空白：空证书在传输层同样会失败，
/// 但那里的错误信息不如入口处直接。
fn reload_tls_params(
    listener_id: &str,
    cert_pem: &str,
    key_pem: &str,
) -> Result<Map<String, Value>, ToolError> {
    let mut params = listener_name_param(listener_id, "listener_reload_tls")?;
    for (key, value) in [("cert_pem", cert_pem), ("key_pem", key_pem)] {
        if value.trim().is_empty() {
            return Err(ToolError::invalid(format!("listener_reload_tls 的 {key} 不能为空")));
        }
        params.insert(key.to_owned(), Value::String(value.to_owned()));
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    #[test]
    fn update_params_flattens_protocol_and_inner_config() {
        let config = json!({
            "protocol": "http",
            "config": { "name": "edge", "hosts": ["10.0.0.5"], "port_bind": 8080 },
            // 视图层字段必须丢弃，不能进入 Core 的配置反序列化。
            "rowKey": "ignored",
        });
        let params = update_params("  edge  ", config).expect("应通过校验");
        assert_eq!(params.get("name").and_then(Value::as_str), Some("edge"));
        assert_eq!(params.get("protocol").and_then(Value::as_str), Some("http"));
        assert_eq!(
            params.get("config").and_then(|value| value.get("port_bind")).and_then(Value::as_u64),
            Some(8080)
        );
        assert!(!params.contains_key("rowKey"));
    }

    #[test]
    fn update_params_rejects_bad_input() {
        assert!(update_params("   ", json!({ "protocol": "http", "config": {} })).is_err());
        assert!(update_params("edge", Value::Null).is_err());
        assert!(update_params("edge", json!({ "config": {} })).is_err());
        assert!(update_params("edge", json!({ "protocol": "http" })).is_err());
        assert!(update_params("edge", json!({ "protocol": 7, "config": {} })).is_err());
        assert!(update_params("edge", json!({ "protocol": "http", "config": [] })).is_err());
    }

    #[test]
    fn delete_params_only_carries_name() {
        let params = delete_params(" edge ").expect("应通过校验");
        assert_eq!(params.len(), 1);
        assert_eq!(params.get("name").and_then(Value::as_str), Some("edge"));
        assert!(delete_params("   ").is_err());
    }

    #[test]
    fn reload_tls_params_keeps_pem_verbatim() {
        let cert = "-----BEGIN CERTIFICATE-----\nAA\n-----END CERTIFICATE-----\n";
        let key = "-----BEGIN PRIVATE KEY-----\nBB\n-----END PRIVATE KEY-----\n";
        let params = reload_tls_params("edge", cert, key).expect("应通过校验");
        assert_eq!(params.get("cert_pem").and_then(Value::as_str), Some(cert));
        assert_eq!(params.get("key_pem").and_then(Value::as_str), Some(key));
        assert!(reload_tls_params("edge", "  ", key).is_err());
        assert!(reload_tls_params("edge", cert, "").is_err());
    }
}
