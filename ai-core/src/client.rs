//! teamserver REST 只读客户端。
//!
//! 只实现 GET：M0 的工具面全是只读的，这里刻意不提供 POST/PUT/DELETE 方法，
//! 免得将来某个工具顺手越界。写能力要在 M1 走审批后单独实现。

use std::time::Duration;

use reqwest::header::{HeaderValue, RETRY_AFTER};
use serde_json::Value;

use crate::config::Config;
use crate::error::{ErrorCode, ToolError};

/// 鉴权头名称，与 `client-cli` 和 teamserver 的中间件保持一致。
pub const API_KEY_HEADER: &str = "x-api-key";
/// 错误响应摘要的最大展示字符数，避免把整页 HTML 塞进错误信息。
const ERROR_BODY_PREVIEW_CHARS: usize = 300;
/// User-Agent，标明调用来源，方便 teamserver 侧排查。
const USER_AGENT: &str = concat!("red-cell-mcp/", env!("CARGO_PKG_VERSION"));

/// teamserver REST 只读客户端。
///
/// 内部复用同一个 `reqwest::Client`，保留连接池；每次请求只带 API key 头。
pub struct TeamserverClient {
    /// 复用的 HTTP 客户端，已按配置设好超时。
    http: reqwest::Client,
    /// teamserver 基地址（无尾斜杠）。
    base_url: String,
    /// 预先构造好的 API key 头值，避免每次请求重新校验字符。
    api_key: HeaderValue,
}

impl TeamserverClient {
    /// 按配置创建客户端。
    pub fn new(config: &Config) -> Result<Self, ToolError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            .user_agent(USER_AGENT)
            .build()
            .map_err(|error| ToolError::server_error(format!("创建 HTTP 客户端失败：{error}")))?;
        let api_key = HeaderValue::from_str(&config.token).map_err(|_| {
            ToolError::new(
                ErrorCode::AuthFailure,
                "API token 含有不能放进 HTTP 头的字符（例如换行），请检查配置",
            )
        })?;
        Ok(Self { http, base_url: config.server.clone(), api_key })
    }

    /// teamserver 基地址，供日志与错误信息使用。
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// GET 一个 `/api/v1/...` 路径并把响应体解析成 JSON。
    ///
    /// 所有失败都在这里映射成稳定错误码，调用方不需要认识 `reqwest::Error`。
    pub async fn get_json(&self, path: &str, query: &[(&str, String)]) -> Result<Value, ToolError> {
        let url = format!("{}{}", self.base_url, path);
        let response = self
            .http
            .get(&url)
            .header(API_KEY_HEADER, self.api_key.clone())
            .query(query)
            .send()
            .await
            .map_err(map_transport_error)?;

        if !response.status().is_success() {
            return Err(map_status_error(response).await);
        }

        let text = response.text().await.map_err(|error| {
            ToolError::new(ErrorCode::ServerError, format!("读取响应体失败：{error}"))
        })?;
        serde_json::from_str(&text).map_err(|error| {
            ToolError::new(ErrorCode::ServerError, format!("响应不是合法 JSON：{error}"))
        })
    }
}

/// 把传输层错误映射成“超时 / 不可达”。
fn map_transport_error(error: reqwest::Error) -> ToolError {
    if error.is_timeout() {
        return ToolError::new(ErrorCode::Timeout, format!("请求 teamserver 超时：{error}"));
    }
    if error.is_connect() {
        return ToolError::new(ErrorCode::Unreachable, format!("连接 teamserver 失败：{error}"));
    }
    // 其余情况（DNS、TLS 握手、请求构造）对操作员来说都是“发不出去”，统一按不可达处理。
    ToolError::new(ErrorCode::Unreachable, format!("请求 teamserver 失败：{error}"))
}

/// 把非 2xx 响应映射成协议错误码，并保留服务端给的说明。
async fn map_status_error(response: reqwest::Response) -> ToolError {
    let status = response.status();
    // `Retry-After` 必须在消费响应体之前读，读完 body 就拿不到头了。
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok());
    let body = response.text().await.unwrap_or_default();
    let detail = summarize_error_body(&body);

    let message = if detail.is_empty() {
        format!("teamserver 返回 HTTP {status}")
    } else {
        format!("teamserver 返回 HTTP {status}：{detail}")
    };

    let code = match status.as_u16() {
        401 | 403 => ErrorCode::AuthFailure,
        404 => ErrorCode::NotFound,
        400 | 422 => ErrorCode::InvalidArgs,
        429 => ErrorCode::RateLimited,
        _ => ErrorCode::ServerError,
    };
    let error = ToolError::new(code, message);
    match retry_after {
        Some(seconds) => error.with_retry_after(seconds),
        None => error,
    }
}

/// 从错误响应体里抽一句人话。
///
/// teamserver 的错误体形如 `{"error":"...","message":"..."}`；解析失败时
/// 退化成截断后的原文。
fn summarize_error_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            return truncate_chars(message, ERROR_BODY_PREVIEW_CHARS);
        }
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return truncate_chars(error, ERROR_BODY_PREVIEW_CHARS);
        }
    }
    truncate_chars(trimmed, ERROR_BODY_PREVIEW_CHARS)
}

/// 按字符（不是字节）截断，避免切碎中文。
fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// 造一个指向 mock server 的客户端配置。
    fn config_for(server: &MockServer, timeout_secs: u64) -> Config {
        Config {
            server: server.uri(),
            token: "test-token".to_owned(),
            timeout_secs,
            cert_fingerprint: None,
        }
    }

    async fn client_for(server: &MockServer) -> TeamserverClient {
        TeamserverClient::new(&config_for(server, 5)).unwrap()
    }

    #[tokio::test]
    async fn returns_json_and_sends_api_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .and(header("x-api-key", "test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"AgentID": 31}])))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let value = client.get_json("/api/v1/agents", &[]).await.unwrap();
        assert_eq!(value[0]["AgentID"], 31);
    }

    #[tokio::test]
    async fn forwards_query_parameters() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/audit"))
            .and(query_param("limit", "5"))
            .and(query_param("offset", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"total": 0})))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let query = vec![("limit", "5".to_owned()), ("offset", "10".to_owned())];
        let value = client.get_json("/api/v1/audit", &query).await.unwrap();
        assert_eq!(value["total"], 0);
    }

    #[tokio::test]
    async fn unauthorized_maps_to_auth_failure() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({"message": "bad key"})))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_json("/api/v1/agents", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::AuthFailure);
        assert!(!error.retryable);
        assert!(error.message.contains("bad key"));
    }

    #[tokio::test]
    async fn forbidden_maps_to_auth_failure() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_json("/api/v1/agents", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::AuthFailure);
    }

    #[tokio::test]
    async fn not_found_maps_to_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents/1f"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_json("/api/v1/agents/1f", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn bad_request_and_unprocessable_map_to_invalid_args() {
        for status in [400_u16, 422] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/agents"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;

            let client = client_for(&server).await;
            let error = client.get_json("/api/v1/agents", &[]).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgs, "HTTP {status}");
        }
    }

    #[tokio::test]
    async fn rate_limit_keeps_retry_after() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "12"))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_json("/api/v1/agents", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::RateLimited);
        assert_eq!(error.retry_after_secs, Some(12));
        assert!(error.retryable);
    }

    #[tokio::test]
    async fn server_error_is_retryable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_json("/api/v1/agents", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::ServerError);
        assert!(error.retryable);
    }

    #[tokio::test]
    async fn malformed_json_maps_to_server_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_json("/api/v1/agents", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::ServerError);
    }

    #[tokio::test]
    async fn dns_failure_maps_to_unreachable() {
        // `.invalid` 是保留 TLD，保证解析失败；这条路径在 reqwest 里是
        // `is_connect()`，与“连上了但响应超时”的 `is_timeout()` 区分开。
        // 注意：某些 Windows 安全软件会把“连本机关闭端口”表现为超时而不是
        // 拒绝，所以不能用 127.0.0.1:1 来断言 Unreachable。
        let config = Config {
            server: "http://does-not-exist.invalid:1".to_owned(),
            token: "t".to_owned(),
            timeout_secs: 2,
            cert_fingerprint: None,
        };
        let client = TeamserverClient::new(&config).unwrap();
        let error = client.get_json("/api/v1/health", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Unreachable);
        assert!(error.retryable);
    }

    #[test]
    fn error_body_prefers_message_field() {
        let summary = summarize_error_body(r#"{"error":"e","message":"human readable"}"#);
        assert_eq!(summary, "human readable");
    }

    #[test]
    fn error_body_falls_back_to_truncated_raw_text() {
        let long = "x".repeat(400);
        let summary = summarize_error_body(&long);
        assert_eq!(summary.chars().count(), ERROR_BODY_PREVIEW_CHARS + 1);
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn empty_error_body_produces_empty_summary() {
        assert!(summarize_error_body("   ").is_empty());
    }
}
