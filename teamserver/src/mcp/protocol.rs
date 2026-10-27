//! JSON-RPC 2.0 消息类型与错误码。
//!
//! MCP 在 JSON-RPC 之上只规定了方法名与结果结构；这里保持最小实现：
//! 只解析请求、只构造响应，不引入第三方 MCP 库，避免为一个端点拖入
//! 一整套 SDK 依赖。

use serde::Deserialize;
use serde_json::{Value, json};

/// JSON-RPC 2.0 与 MCP 使用的标准错误码。
pub mod error_code {
    /// 请求体不是合法 JSON。
    pub const PARSE_ERROR: i64 = -32700;
    /// 消息结构不是合法 JSON-RPC 请求。
    pub const INVALID_REQUEST: i64 = -32600;
    /// 方法不存在。
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// 参数缺失或类型不对。
    pub const INVALID_PARAMS: i64 = -32602;
    /// 服务端内部错误。
    pub const INTERNAL_ERROR: i64 = -32603;
    /// MCP 专用：资源不存在（`resources/read` 用）。
    pub const RESOURCE_NOT_FOUND: i64 = -32002;
}

/// 一条 JSON-RPC 请求。
///
/// `id` 缺省表示通知：服务端必须执行但不得回包。`params` 缺省按空对象处理，
/// 因为 MCP 的 `ping`、`tools/list` 都不带参数。
#[derive(Debug, Clone, Deserialize)]
pub struct JsonRpcRequest {
    /// 协议版本，固定为 `"2.0"`。
    #[serde(default)]
    pub jsonrpc: String,
    /// 请求 ID；`None` 表示通知。
    #[serde(default)]
    pub id: Option<Value>,
    /// 方法名，例如 `tools/call`。
    pub method: String,
    /// 方法参数。
    #[serde(default)]
    pub params: Value,
}

/// 需要回包的处理失败。
///
/// 工具执行失败不走这里：按 MCP 约定应返回 `isError: true` 的结果，让模型
/// 自己决定是否重试；这里只承载协议层错误（参数不合法、方法不存在等）。
#[derive(Debug, Clone)]
pub struct RpcFailure {
    /// JSON-RPC 错误码。
    pub code: i64,
    /// 中文说明。
    pub message: String,
}

impl RpcFailure {
    /// 构造任意错误。
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    /// 参数不合法。
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(error_code::INVALID_PARAMS, message)
    }

    /// 服务端内部错误。
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(error_code::INTERNAL_ERROR, message)
    }

    /// 资源不存在。
    pub fn resource_not_found(message: impl Into<String>) -> Self {
        Self::new(error_code::RESOURCE_NOT_FOUND, message)
    }
}

/// 构造成功响应。
pub fn success(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// 构造失败响应。
pub fn failure(id: Value, code: i64, message: impl Into<String>) -> Value {
    let message = message.into();
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}
