//! listener 域命令：列表、新建、启停。
//!
//! 命令签名与前端 `master/src/lib/commands.ts` / `listenerActions.ts` 锁定：
//! - `listener_list` 无参数，返回 listener 摘要数组；
//! - `listener_create` 入参 `{ config }`，`config` 是完整 `ListenerConfig`
//!   （`{ protocol, config: {...} }`）；
//! - `listener_toggle` 入参 `{ listenerId, active }`；
//! - `listener_update` 入参 `{ listenerId, config }`，`config` 形如
//!   `{ protocol, config: {...} }`，解析后把 trim 过的 `listenerId` 作为名称传入；
//! - `listener_delete` 入参 `{ listenerId }`；
//! - `listener_reload_tls` 入参 `{ listenerId, certPem, keyPem }`。
//!
//! 本层只做前端参数校验与键名映射，随后直接调用 `Core` 上的强类型 listener
//! Service；名称校验、启动绑定、TLS 加载与事件广播全部留在 `smartlink-app`。

use std::sync::Arc;

use red_cell_common::ListenerConfig;
use serde::Serialize;
use serde_json::{Map, Value, json};
use smartlink_app::Core;
use smartlink_core::ai::types::ToolError;
use tauri::State;

use super::to_command_error;

/// 回包序列化失败的错误码，与 app 派发层口径一致。
const SERIALIZE_FAILED_CODE: &str = "SERIALIZE_FAILED";

/// listener 列表。
///
/// 直接返回强类型 Service 的派发结果序列化值（每项为 `ListenerSummary`
/// 序列化结果，HTTPS 监听器附带实时 `tls_cert` 摘要）。
#[tauri::command]
pub async fn listener_list(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let views = state.inner().listener_list_typed().await.map_err(to_command_error)?;
    command_json(&views, "listener 列表")
}

/// 新建 listener。
///
/// 前端把配置包在 `config` 键里传入（`listenerCreate({ config })`）；
/// 这里校验形状并反序列化为 `ListenerConfig` 后直调强类型 Service。
#[tauri::command]
pub async fn listener_create(state: State<'_, Arc<Core>>, config: Value) -> Result<Value, String> {
    let config = create_config(config).map_err(to_command_error)?;
    let summary = state.inner().listener_create_typed(config).await.map_err(to_command_error)?;
    command_json(&summary, "listener 摘要")
}

/// 启动或停止 listener。
///
/// `active == true` 走启动，否则走停止；界面当前传的是监听器名字，本层先
/// trim 并拒绝空串，再直接调用对应的强类型 Service。
#[tauri::command]
pub async fn listener_toggle(
    state: State<'_, Arc<Core>>,
    listener_id: String,
    active: bool,
) -> Result<Value, String> {
    let name = listener_name(&listener_id, "listener_toggle").map_err(to_command_error)?;
    let core = state.inner();
    let summary = if active {
        core.listener_start_typed(&name).await
    } else {
        core.listener_stop_typed(&name).await
    }
    .map_err(to_command_error)?;
    command_json(&summary, "listener 摘要")
}

/// 整体替换 listener 配置。
///
/// 前端把 Core 的完整配置体放在 `config` 键里（`{ protocol, config: {...} }`），
/// 本层按原规则校验并解析成 `ListenerConfig`，再把 `listenerId` 映射成名称。
#[tauri::command]
pub async fn listener_update(
    state: State<'_, Arc<Core>>,
    listener_id: String,
    config: Value,
) -> Result<Value, String> {
    let (name, config) = update_config(&listener_id, config).map_err(to_command_error)?;
    let summary =
        state.inner().listener_update_typed(&name, config).await.map_err(to_command_error)?;
    command_json(&summary, "listener 摘要")
}

/// 删除 listener。
///
/// 运行中的监听器由 `ListenerManager` 先停掉监听 socket 再删库，本层不重复
/// 处理生命周期；返回体回显被删对象的名称与 `deleted` 标记。
#[tauri::command]
pub async fn listener_delete(
    state: State<'_, Arc<Core>>,
    listener_id: String,
) -> Result<Value, String> {
    let name = listener_name(&listener_id, "listener_delete").map_err(to_command_error)?;
    let deleted = state.inner().listener_delete_typed(&name).await.map_err(to_command_error)?;
    Ok(json!({ "name": name, "deleted": deleted }))
}

/// 热加载运行中 HTTPS listener 的证书。
///
/// 证书链与私钥都以 PEM 文本原样透传；解析、配对、过期校验全部在传输层完成。
/// 本层只做 camelCase → snake_case 的键名映射和空白校验。
#[tauri::command]
pub async fn listener_reload_tls(
    state: State<'_, Arc<Core>>,
    listener_id: String,
    cert_pem: String,
    key_pem: String,
) -> Result<Value, String> {
    let name = reload_tls_name(&listener_id, &cert_pem, &key_pem).map_err(to_command_error)?;
    let reloaded = state
        .inner()
        .listener_reload_tls_typed(&name, &cert_pem, &key_pem)
        .await
        .map_err(to_command_error)?;
    Ok(json!({ "name": name, "reloaded": reloaded }))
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
    let name = listener_name(&listener_id, "listener_export_tls_cert").map_err(to_command_error)?;
    let exported =
        state.inner().listener_export_tls_cert_typed(&name).await.map_err(to_command_error)?;
    let cert_pem = exported.cert_pem;
    let default_name =
        if exported.filename.is_empty() { "listener.crt".to_owned() } else { exported.filename };

    let target = rfd::AsyncFileDialog::new()
        .set_title("导出监听器 TLS 证书 (PEM)")
        .set_file_name(default_name)
        .add_filter("PEM 证书 (*.crt, *.pem)", &["crt", "pem"])
        .add_filter("所有文件", &["*"])
        .save_file()
        .await;

    let Some(handle) = target else {
        return Ok(json!({ "saved": false }));
    };

    let path = handle.path().to_path_buf();
    std::fs::write(&path, cert_pem.as_bytes())
        .map_err(|error| format!("EXPORT_FAILED: 写入证书文件失败：{error}"))?;
    Ok(json!({
        "saved": true,
        "path": path.display().to_string(),
    }))
}

/// 把强类型 Service 的返回值序列化成前端可读的 JSON。
fn command_json<T: Serialize>(value: &T, what: &str) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| {
        to_command_error(ToolError::api(
            SERIALIZE_FAILED_CODE,
            format!("序列化 {what} 失败：{error}"),
        ))
    })
}

/// 校验 listener 名并返回 trim 后的值；`listenerId` ↔ `name` 的映射只保留在这一处，
/// 写命令和启停共用同一套 trim / 空白拒绝规则。
fn listener_name(listener_id: &str, command: &str) -> Result<String, ToolError> {
    let name = listener_id.trim();
    if name.is_empty() {
        return Err(ToolError::invalid(format!("{command} 的 listenerId 不能为空")));
    }
    Ok(name.to_owned())
}

/// 解析完整配置体为强类型 `ListenerConfig`，错误消息与 app 派发层口径保持一致。
fn parse_config(value: Value) -> Result<ListenerConfig, ToolError> {
    serde_json::from_value(value)
        .map_err(|error| ToolError::invalid(format!("listener 配置非法：{error}")))
}

/// 校验并取出 `listener_create` 的配置体。
///
/// Tauri 已在缺键时拦截，这里补一层“必须是对象”的检查：前端误传 `null`
/// 或字符串时，直接给出参数错误，而不是把 serde 的反序列化细节抛给用户。
fn create_config(config: Value) -> Result<ListenerConfig, ToolError> {
    if !config.is_object() {
        return Err(ToolError::invalid("listener_create 的 config 必须是 JSON 对象"));
    }
    if config.as_object().is_some_and(Map::is_empty) {
        return Err(ToolError::invalid("listener_create 的 config 不能为空对象"));
    }
    parse_config(config)
}

/// 校验并解析 `listener_update` 的入参，返回 `(名称, 强类型配置)`。
///
/// 只透传协议与内层 config 两个键；前端混进来的视图字段（行 key、展示名等）
/// 一律丢弃，避免污染 Core 侧的配置反序列化。
fn update_config(listener_id: &str, config: Value) -> Result<(String, ListenerConfig), ToolError> {
    let name = listener_name(listener_id, "listener_update")?;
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
    let mut envelope = Map::new();
    envelope.insert("protocol".to_owned(), protocol);
    envelope.insert("config".to_owned(), inner);
    Ok((name, parse_config(Value::Object(envelope))?))
}

/// 校验 `listener_reload_tls` 的名称与 PEM 非空，返回 trim 后的名称。
///
/// PEM 文本按原样透传（保留换行），只拒绝纯空白：空证书在传输层同样会失败，
/// 但那里的错误信息不如入口处直接。
fn reload_tls_name(listener_id: &str, cert_pem: &str, key_pem: &str) -> Result<String, ToolError> {
    let name = listener_name(listener_id, "listener_reload_tls")?;
    for (key, value) in [("cert_pem", cert_pem), ("key_pem", key_pem)] {
        if value.trim().is_empty() {
            return Err(ToolError::invalid(format!("listener_reload_tls 的 {key} 不能为空")));
        }
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::ListenerProtocol;
    use serde_json::json;

    /// 最小合法 listener 配置；测试里按需替换字段。
    fn http_config() -> Value {
        json!({
            "protocol": "http",
            "config": {
                "name": "edge",
                "hosts": ["10.0.0.5"],
                "host_bind": "0.0.0.0",
                "host_rotation": "random",
                "port_bind": 8080,
                "port_conn": 443,
                "secure": false,
            },
        })
    }

    #[test]
    fn listener_name_trims_and_rejects_blank() {
        // 前端表单常把空格原样带下来：trim 后仍非空就继续，纯空白才报错。
        assert_eq!(listener_name("  edge  ", "listener_toggle").unwrap(), "edge");
        let error = listener_name("   ", "listener_toggle").unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("listener_toggle 的 listenerId 不能为空"), "{error:?}");
    }

    #[test]
    fn listener_name_reports_the_calling_command() {
        let delete = listener_name("", "listener_delete").unwrap_err();
        assert!(delete.message.contains("listener_delete"), "{delete:?}");

        let export = listener_name("   ", "listener_export_tls_cert").unwrap_err();
        assert!(export.message.contains("listener_export_tls_cert"), "{export:?}");
    }

    #[test]
    fn create_config_requires_non_empty_object() {
        let empty = create_config(Value::Object(Map::new())).unwrap_err();
        assert_eq!(empty.code, "INVALID_ARGS");
        assert!(empty.message.contains("不能为空对象"), "{empty:?}");

        let not_object = create_config(Value::Null).unwrap_err();
        assert!(not_object.message.contains("必须是 JSON 对象"), "{not_object:?}");
        let string = create_config(Value::String("{}".to_owned())).unwrap_err();
        assert!(string.message.contains("必须是 JSON 对象"), "{string:?}");
    }

    #[test]
    fn create_config_parses_listener_config() {
        let config = create_config(http_config()).expect("合法配置应解析成功");
        assert_eq!(config.name(), "edge");
        assert_eq!(config.protocol(), ListenerProtocol::Http);
    }

    #[test]
    fn create_config_reports_invalid_config_with_prefix() {
        let error =
            create_config(json!({ "protocol": "http", "config": { "name": "edge" } })).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.starts_with("listener 配置非法："), "{error:?}");
    }

    #[test]
    fn update_config_flattens_protocol_and_inner_config() {
        let inner = http_config()["config"].clone();
        let config = json!({
            "protocol": "http",
            "config": inner,
            // 视图层字段必须丢弃，不能进入 Core 的配置反序列化。
            "rowKey": "ignored",
        });
        let (name, parsed) = update_config("  edge  ", config).expect("应通过校验");
        assert_eq!(name, "edge");
        assert_eq!(parsed.name(), "edge");
        assert_eq!(parsed.protocol(), ListenerProtocol::Http);
    }

    #[test]
    fn update_config_rejects_bad_input() {
        assert!(update_config("   ", http_config()).is_err());
        assert!(update_config("edge", Value::Null).is_err());
        assert!(
            update_config("edge", json!({ "config": http_config()["config"].clone() })).is_err()
        );
        assert!(update_config("edge", json!({ "protocol": "http" })).is_err());
        assert!(update_config("edge", json!({ "protocol": 7, "config": {} })).is_err());
        assert!(update_config("edge", json!({ "protocol": "http", "config": [] })).is_err());

        let invalid =
            update_config("edge", json!({ "protocol": "http", "config": { "name": "edge" } }))
                .unwrap_err();
        assert_eq!(invalid.code, "INVALID_ARGS");
        assert!(invalid.message.starts_with("listener 配置非法："), "{invalid:?}");
    }

    #[test]
    fn reload_tls_name_keeps_pem_verbatim_and_rejects_blank() {
        let cert = "-----BEGIN CERTIFICATE-----\nAA\n-----END CERTIFICATE-----\n";
        let key = "-----BEGIN PRIVATE KEY-----\nBB\n-----END PRIVATE KEY-----\n";
        assert_eq!(reload_tls_name("  edge  ", cert, key).unwrap(), "edge");
        assert!(reload_tls_name("   ", cert, key).is_err());

        let blank_cert = reload_tls_name("edge", "  ", key).unwrap_err();
        assert!(blank_cert.message.contains("cert_pem"), "{blank_cert:?}");
        let blank_key = reload_tls_name("edge", cert, "").unwrap_err();
        assert!(blank_key.message.contains("key_pem"), "{blank_key:?}");
    }
}
