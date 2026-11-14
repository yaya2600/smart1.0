//! 凭据域命令：分页列表、单条详情、外部回灌。
//!
//! 前端契约来自 `master/src/lib/commands.ts`：
//! - `credential_list` 对应旧 REST 的 `GET /credentials`（分页 + 名称/操作员过滤）；
//! - `credential_show` 对应 `GET /credentials/{id}`；
//! - `credential_create` 对应 `POST /credentials`（外部工具链回灌）。
//!
//! 本层只做两件事：把 Tauri 的 camelCase 形参折成 dispatch 认识的 snake_case
//! 参数对象，再把 `ToolError` 转成前端可读字符串。分页 clamp、字段校验、
//! 合成 agent 与落库顺序全部留在 app / core。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::State;

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：分页列出凭据。
const SESSION_CREDENTIAL_LIST: &str = "credential.list";
/// 会话命令名：读取单条凭据详情。
const SESSION_CREDENTIAL_SHOW: &str = "credential.show";
/// 会话命令名：写入一条回灌凭据。
const SESSION_CREDENTIAL_CREATE: &str = "credential.create";

/// 分页列出凭据。
///
/// `name` / `operator` 是子串包含过滤；空白串必须当作「不过滤」，否则
/// dispatch 侧会把空串原样塞进 SQL 的 LIKE 条件，把结果收窄成全空。
/// `limit` / `offset` 缺省不落键，由 core 用默认页大小与 0 偏移。
#[tauri::command]
pub async fn credential_list(
    state: State<'_, Arc<Core>>,
    name: Option<String>,
    operator: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Value, String> {
    let params = list_params(name, operator, limit, offset);
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_CREDENTIAL_LIST, params))
        .await
        .map_err(to_command_error)
}

/// 读取单条凭据详情。
///
/// id 用 `i64`：数据库主键是 64 位整数，前端传超过 32 位的编号也不会被截断。
#[tauri::command]
pub async fn credential_show(state: State<'_, Arc<Core>>, id: i64) -> Result<Value, String> {
    let mut params = Map::new();
    params.insert("id".to_owned(), Value::from(id));
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_CREDENTIAL_SHOW, params))
        .await
        .map_err(to_command_error)
}

/// 写入一条回灌凭据。
///
/// `name` / `content` 必填；其余可选，缺省不落键，交给 core 决定是否写进
/// metadata。`port` 用 `Option<u16>`：越界值在 Tauri 反序列化阶段就被拒绝，
/// 不会带着非法端口进入业务层。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn credential_create(
    state: State<'_, Arc<Core>>,
    name: String,
    content: String,
    kind: Option<String>,
    host: Option<String>,
    protocol: Option<String>,
    port: Option<u16>,
    domain: Option<String>,
    secret_kind: Option<String>,
) -> Result<Value, String> {
    let params = create_params(name, content, kind, host, protocol, port, domain, secret_kind);
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_CREDENTIAL_CREATE, params))
        .await
        .map_err(to_command_error)
}

/// 折出 `credential.list` 的参数对象。
///
/// 文本过滤先 trim：空白串视为未指定，不落键。这个判断必须在命令层做，
/// dispatch 的 `param_opt_str` 只认 `as_str`，空串会被当成有效过滤值。
fn list_params(
    name: Option<String>,
    operator: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Map<String, Value> {
    let mut params = Map::new();
    if let Some(name) = trim_filter(name) {
        params.insert("name".to_owned(), Value::String(name));
    }
    if let Some(operator) = trim_filter(operator) {
        params.insert("operator".to_owned(), Value::String(operator));
    }
    if let Some(limit) = limit {
        params.insert("limit".to_owned(), Value::from(limit));
    }
    if let Some(offset) = offset {
        params.insert("offset".to_owned(), Value::from(offset));
    }
    params
}

/// 折出 `credential.create` 的参数对象。
///
/// `name` / `content` 原样传入：core 侧负责 trim 与非空校验，命令层不重复
/// 判定，避免两处规则出现分歧。可选文本按 `Some` 落键，空串由 core 的
/// `optional_string` 过滤（它会 trim 后判空）。
fn create_params(
    name: String,
    content: String,
    kind: Option<String>,
    host: Option<String>,
    protocol: Option<String>,
    port: Option<u16>,
    domain: Option<String>,
    secret_kind: Option<String>,
) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("name".to_owned(), Value::String(name));
    params.insert("content".to_owned(), Value::String(content));
    if let Some(kind) = kind {
        params.insert("kind".to_owned(), Value::String(kind));
    }
    if let Some(host) = host {
        params.insert("host".to_owned(), Value::String(host));
    }
    if let Some(protocol) = protocol {
        params.insert("protocol".to_owned(), Value::String(protocol));
    }
    if let Some(port) = port {
        // metadata 里存整数端口；前端表单值是字符串，解析在页面层完成。
        params.insert("port".to_owned(), Value::from(port));
    }
    if let Some(domain) = domain {
        params.insert("domain".to_owned(), Value::String(domain));
    }
    // dispatch 侧读的是 snake_case 的 `secret_kind`。
    if let Some(secret_kind) = secret_kind {
        params.insert("secret_kind".to_owned(), Value::String(secret_kind));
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

    /// 缺省的可选参数不能落键：core 会用默认页大小与 0 偏移。
    #[test]
    fn list_params_skip_absent_optionals() {
        let params = list_params(None, None, None, None);
        assert!(!params.contains_key("name"));
        assert!(!params.contains_key("operator"));
        assert!(!params.contains_key("limit"));
        assert!(!params.contains_key("offset"));
    }

    /// 空白过滤串必须当成未指定；否则空串会作为 LIKE 条件把结果收窄成全空。
    #[test]
    fn list_params_drop_blank_filters() {
        let params = list_params(Some("   ".to_owned()), Some("\t".to_owned()), None, None);
        assert!(!params.contains_key("name"));
        assert!(!params.contains_key("operator"));

        let params = list_params(Some(" admin ".to_owned()), Some("alice".to_owned()), None, None);
        assert_eq!(params.get("name").and_then(Value::as_str), Some("admin"));
        assert_eq!(params.get("operator").and_then(Value::as_str), Some("alice"));
    }

    /// 分页参数按整数值落键，前端传字符串不会进来（Tauri 已做类型转换）。
    #[test]
    fn list_params_keep_paging_as_numbers() {
        let params = list_params(None, None, Some(20), Some(40));
        assert_eq!(params.get("limit").and_then(Value::as_u64), Some(20));
        assert_eq!(params.get("offset").and_then(Value::as_u64), Some(40));
    }

    /// `credential.create` 的可选字段必须用 dispatch 认识的 snake_case 键名，
    /// 且端口是 JSON 数字而不是字符串。
    #[test]
    fn create_params_map_optional_fields() {
        let params = create_params(
            "svc".to_owned(),
            "secret".to_owned(),
            Some("password".to_owned()),
            Some("10.0.0.5".to_owned()),
            Some("https".to_owned()),
            Some(443),
            Some("example.com".to_owned()),
            Some("password".to_owned()),
        );
        assert_eq!(params.get("name").and_then(Value::as_str), Some("svc"));
        assert_eq!(params.get("content").and_then(Value::as_str), Some("secret"));
        assert_eq!(params.get("host").and_then(Value::as_str), Some("10.0.0.5"));
        assert_eq!(params.get("protocol").and_then(Value::as_str), Some("https"));
        assert_eq!(params.get("port").and_then(Value::as_u64), Some(443));
        assert_eq!(params.get("domain").and_then(Value::as_str), Some("example.com"));
        assert_eq!(params.get("secret_kind").and_then(Value::as_str), Some("password"));
        // camelCase 键不能漏进 dispatch 参数对象。
        assert!(!params.contains_key("secretKind"));
    }

    /// 可选字段缺省时不落键，core 侧就用不到该 metadata 项。
    #[test]
    fn create_params_skip_absent_optionals() {
        let params = create_params(
            "svc".to_owned(),
            "secret".to_owned(),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(!params.contains_key("kind"));
        assert!(!params.contains_key("host"));
        assert!(!params.contains_key("protocol"));
        assert!(!params.contains_key("port"));
        assert!(!params.contains_key("domain"));
        assert!(!params.contains_key("secret_kind"));
    }
}
