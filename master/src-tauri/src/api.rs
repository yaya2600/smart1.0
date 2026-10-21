//! master 与 teamserver 之间的 REST 代理层。
//!
//! 为什么要在 Rust 侧代理而不是前端 fetch：
//! teamserver 未开启任何 CORS（全仓库检索 `cors|CorsLayer` 零命中），浏览器
//! 直接 fetch 会被预检请求拦截；此外 teamserver 使用自签 TLS 证书，浏览器
//! 无法校验证书链。由 Rust 侧 reqwest 发出请求可以同时绕开这两个限制，
//! 且不需要改动 teamserver 一行代码。
use std::sync::RwLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

/// HTTP 请求超时，单位毫秒。取 10 秒：足以覆盖同机 REST 查询，
/// 又能在 teamserver 未启动时快速失败，不让界面长时间转圈。
const HTTP_TIMEOUT_MS: u64 = 10_000;

/// 前端事件名：连接配置变化时广播，供状态栏与首页即时刷新。
const EVENT_CONNECTION_CHANGED: &str = "connection-changed";

/// master 连接到 teamserver 所需的配置，由设置页写入并跨会话保留。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    /// teamserver 基础地址，例如 `https://127.0.0.1:40056`（不带结尾斜杠）。
    pub base_url: String,
    /// profile `Api` 块中的 API key，请求时放入 `x-api-key` 头。
    pub api_key: String,
}

impl ServerConfig {
    /// 开箱即用的默认连接。
    ///
    /// 取值必须与前端 `apiClient.ts` 的 `DEFAULT_CONNECTION` 完全一致：
    /// 本地 teamserver 默认监听 `https://127.0.0.1:40056`，
    /// profile `profiles/havoc.yaotl` 的 `Api` 块示例 key 为 `changeme-api-key`。
    pub fn default_connection() -> Self {
        Self {
            base_url: "https://127.0.0.1:40056".to_string(),
            api_key: "changeme-api-key".to_string(),
        }
    }
}

/// Tauri 托管状态：当前生效的连接配置。None 表示尚未配置。
///
/// 用标准库 `RwLock` 而非 tokio 版本：所有临界区只做一次 Option 克隆，
/// 不跨越 `.await`，因此不需要异步锁，也省掉一份 tokio 依赖。
#[derive(Default)]
pub struct ConnectionState {
    config: RwLock<Option<ServerConfig>>,
}

impl ConnectionState {
    /// 读取当前配置的副本；未配置时回落到默认连接。    ///    /// 为什么默认就有值：前端首屏就会请求 `/api/v1/agents`，若这里返回 None，    /// 所有请求都会以 "connection is not configured" 失败，界面只能永远展示    /// 演示数据。预置一份与前端 DEFAULT_CONNECTION 一致的初始值做到开箱即用；    /// 用户在设置页保存后由 `replace` 覆盖为用户配置。
    fn snapshot(&self) -> Option<ServerConfig> {
        // 锁 poisoned 只会发生在临界区内 panic；这里临界区仅一次 clone，
        // 故以 unwrap_or_else 恢复出可用值而不是传播 panic。
        let guard = self.config.read().unwrap_or_else(|poisoned| poisoned.into_inner());        Some(guard.clone().unwrap_or_else(ServerConfig::default_connection))
    }

    /// 覆盖当前配置，返回写入后的副本。
    fn replace(&self, config: ServerConfig) -> ServerConfig {
        let mut guard = self.config.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(config.clone());
        config
    }
}

/// 构造 HTTP 客户端。
///
/// 开发环境 teamserver 用 `resolve_or_persist_tls_identity` 现场生成自签证书，
/// 因此这里必须关闭证书链与主机名校验，否则所有请求都会在 TLS 握手阶段失败。
/// 生产部署应替换为固定证书指纹校验。
fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .timeout(Duration::from_millis(HTTP_TIMEOUT_MS))
        .build()
        .map_err(|error| format!("failed to build http client: {error}"))
}

/// 保存连接配置（去掉首尾空白与结尾斜杠），并广播连接变化事件。
#[tauri::command]
pub async fn save_connection(
    app: AppHandle,
    state: State<'_, ConnectionState>,
    config: ServerConfig,
) -> Result<ServerConfig, String> {
    let normalized = ServerConfig {
        base_url: config.base_url.trim().trim_end_matches('/').to_string(),
        api_key: config.api_key.trim().to_string(),
    };
    let saved = state.replace(normalized);
    app.emit(EVENT_CONNECTION_CHANGED, &saved)
        .map_err(|error| format!("failed to emit {EVENT_CONNECTION_CHANGED}: {error}"))?;
    Ok(saved)
}

/// 读取当前连接配置。
#[tauri::command]
pub async fn get_connection(state: State<'_, ConnectionState>) -> Result<Option<ServerConfig>, String> {
    Ok(state.snapshot())
}

/// 通用 GET 代理：`path` 形如 `/api/v1/agents`。
///
/// 直接返回响应体文本，由前端按各自结构解析，避免此层反向依赖
/// teamserver 的全部响应类型。非 2xx 统一转成 Err，让前端走进错误分支。
#[tauri::command]
pub async fn api_get(state: State<'_, ConnectionState>, path: String) -> Result<String, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);
    let response = build_client()?
        .get(&url)
        .header("x-api-key", &config.api_key)
        .send()
        .await
        .map_err(|error| format!("request {url} failed: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;
    if !status.is_success() {
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }
    Ok(body)
}

/// 通用 JSON 请求代理：`method` 为 HTTP 方法，`path` 形如 `/api/v1/agents`。
///
/// `body` 为可选 JSON 文本；`None` 时发送不带请求体的请求（例如 DELETE）。
/// 与 [`api_get`] 相同的约定：直接返回响应体文本，非 2xx 统一转成 Err。
///
/// 之所以单独拆出而不是让前端传 method 字符串：Rust 侧用强类型的
/// [`reqwest::Method`]，非法方法在编译期就被拒，也避免前端误传 TRACE
/// 之类 teamserver 未实现的方法。
#[tauri::command]
pub async fn api_request(
    state: State<'_, ConnectionState>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<String, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);

    // 只放行 master 实际用到的方法，其余一律拒绝，避免成为任意方法的开放代理。
    let request_method = match method.trim().to_ascii_uppercase().as_str() {
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "DELETE" => reqwest::Method::DELETE,
        other => {
            return Err(format!(
                "unsupported http method `{other}` for {url}: expected POST, PUT or DELETE"
            ));
        }
    };

    let mut request = build_client()?
        .request(request_method, &url)
        .header("x-api-key", &config.api_key);
    if let Some(payload) = body {
        request = request
            .header("content-type", "application/json")
            .body(payload);
    }

    let response = request
        .send()
        .await
        .map_err(|error| format!("request {url} failed: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;
    if !status.is_success() {
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }
    Ok(body)
}
