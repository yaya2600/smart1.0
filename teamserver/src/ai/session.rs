//! 进程内 REST 调用通道。
//!
//! AI 工具不直接操作数据库或 registry，而是复用会话 WebSocket 的
//! `session_api_dispatch_line`：它把一条 `cmd + JSON` 变成一次真实的
//! `/api/v1` 请求，并原样带上调用方的凭据。
//!
//! 这样做有三个好处：
//! 1. 审计、RBAC、参数校验与普通客户端完全一致，不产生第二套写入路径；
//! 2. 工具只需关心 JSON，不需要理解 `TeamserverState` 内部结构；
//! 3. 同一个工具既能服务 master 的 AI 循环，也能服务外部 MCP 客户端。

use std::net::SocketAddr;

use axum::Router;
use serde_json::Value;

use crate::api::session::{SessionCredential, session_api_dispatch_line};

use super::types::ToolError;

/// 绑定了一次调用身份的进程内 REST 客户端。
#[derive(Clone)]
pub struct SessionApi {
    /// 只含 `/api/v1` 的 Router，已注入 `TeamserverState`。
    router: Router,
    /// 调用方 IP，写入审计详情并供限流使用。
    client_ip: SocketAddr,
    /// 调用方凭据：API key 或 operator session token。
    credential: SessionCredential,
}

impl SessionApi {
    /// 构造一个绑定到指定身份的调用通道。
    pub(crate) fn new(
        router: Router,
        client_ip: SocketAddr,
        credential: SessionCredential,
    ) -> Self {
        Self { router, client_ip, credential }
    }

    /// 执行一条会话命令，成功返回 `data`，失败返回带错误码的 [`ToolError`]。
    pub async fn call(&self, cmd: &str, args: &Value) -> Result<Value, ToolError> {
        let line = session_api_dispatch_line(
            &self.router,
            cmd,
            args,
            self.client_ip,
            self.credential.clone(),
        )
        .await;
        let envelope: Value = serde_json::from_str(&line)
            .map_err(|e| ToolError::api("INVALID_DISPATCH_RESPONSE", e.to_string()))?;

        if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(envelope.get("data").cloned().unwrap_or(Value::Null));
        }

        let code = envelope.get("error").and_then(Value::as_str).unwrap_or("API_ERROR").to_owned();
        let message = envelope
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("teamserver 内部接口调用失败")
            .to_owned();
        Err(ToolError::api(code, message))
    }

    /// 读取 loot 的二进制内容。
    ///
    /// `loot.show` 走的是 `application/octet-stream` 响应，会话信封会自动
    /// 转成 `{"encoding":"base64","data":"..."}`；这里解回原始字节。
    pub async fn loot_bytes(&self, loot_id: i64) -> Result<Vec<u8>, ToolError> {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD as BASE64;

        let data =
            self.call("loot.show", &serde_json::json!({ "id": loot_id.to_string() })).await?;

        let encoded = data
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::api("INVALID_LOOT_RESPONSE", "loot 响应缺少 data 字段"))?;
        BASE64.decode(encoded).map_err(|e| ToolError::api("INVALID_LOOT_BASE64", e.to_string()))
    }
}
