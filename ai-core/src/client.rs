//! teamserver REST 客户端。
//!
//! 同时提供只读与写两类方法：写方法本身**不做任何审批判断**，审批由
//! `tool.rs` 在调用这些方法之前完成。把审批和传输分开，是为了让每个写工具
//! 都必须显式拿到一次性 token，而不能在客户端层“顺手”放行。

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
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            .user_agent(USER_AGENT);
        // 配了指纹就必须走指纹校验：忽略该字段会让自签 teamserver 直接不可达。
        if let Some(fingerprint) = config.cert_fingerprint.as_deref() {
            builder = builder.use_preconfigured_tls(crate::tls::build_pinned_config(fingerprint)?);
        }
        let http = builder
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

    /// POST 一个 JSON 请求体，并把响应解析成 JSON。
    pub async fn post_json(&self, path: &str, body: &Value) -> Result<Value, ToolError> {
        let url = format!("{}{}", self.base_url, path);
        let response = self
            .http
            .post(&url)
            .header(API_KEY_HEADER, self.api_key.clone())
            .json(body)
            .send()
            .await
            .map_err(map_transport_error)?;
        decode_json(response).await
    }

    /// PUT 一个无请求体的接口（监听器启停）。
    pub async fn put_json(&self, path: &str) -> Result<Value, ToolError> {
        let url = format!("{}{}", self.base_url, path);
        let response = self
            .http
            .put(&url)
            .header(API_KEY_HEADER, self.api_key.clone())
            .send()
            .await
            .map_err(map_transport_error)?;
        decode_json(response).await
    }

    /// DELETE 一个接口，可带查询参数。
    pub async fn delete_json(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Value, ToolError> {
        let url = format!("{}{}", self.base_url, path);
        let response = self
            .http
            .delete(&url)
            .header(API_KEY_HEADER, self.api_key.clone())
            .query(query)
            .send()
            .await
            .map_err(map_transport_error)?;
        decode_json(response).await
    }

    /// GET 原始字节（例如截图 loot），返回 `(字节, MIME 类型)`。
    ///
    /// MIME 先信服务端声明的 `Content-Type`；缺失或不合法时按 PNG / BMP
    /// 魔数兜底，最后退到 `application/octet-stream`，避免把二进制当文本解析。
    pub async fn get_bytes(&self, path: &str) -> Result<(Vec<u8>, String), ToolError> {
        let url = format!("{}{}", self.base_url, path);
        let response = self
            .http
            .get(&url)
            .header(API_KEY_HEADER, self.api_key.clone())
            .send()
            .await
            .map_err(map_transport_error)?;

        if !response.status().is_success() {
            return Err(map_status_error(response).await);
        }

        let declared = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let bytes = response.bytes().await.map_err(|error| {
            ToolError::new(ErrorCode::ServerError, format!("读取响应字节失败：{error}"))
        })?;
        let mime_type = match declared {
            Some(value) => value,
            None => sniff_binary_mime(&bytes),
        };
        Ok((bytes.to_vec(), mime_type))
    }
}

/// 解析 JSON 响应：204 视为空结果，非 2xx 交给统一错误映射。
async fn decode_json(response: reqwest::Response) -> Result<Value, ToolError> {
    if !response.status().is_success() {
        return Err(map_status_error(response).await);
    }
    if response.status() == reqwest::StatusCode::NO_CONTENT {
        return Ok(Value::Null);
    }
    let text = response.text().await.map_err(|error| {
        ToolError::new(ErrorCode::ServerError, format!("读取响应体失败：{error}"))
    })?;
    serde_json::from_str(&text).map_err(|error| {
        ToolError::new(ErrorCode::ServerError, format!("响应不是合法 JSON：{error}"))
    })
}

/// 按文件头猜 MIME；只认截图实际会产生的两种格式。
fn sniff_binary_mime(bytes: &[u8]) -> String {
    /// PNG 文件头。
    const PNG_MAGIC: [u8; 4] = [0x89, 0x50, 0x4E, 0x47];
    /// BMP 文件头。
    const BMP_MAGIC: [u8; 2] = [0x42, 0x4D];
    if bytes.starts_with(&PNG_MAGIC) {
        return "image/png".to_owned();
    }
    if bytes.starts_with(&BMP_MAGIC) {
        return "image/bmp".to_owned();
    }
    "application/octet-stream".to_owned()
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
        // 409 是明确的状态冲突（例如 listener_already_running），请求没有生效；
        // 归到 SERVER_ERROR 会被当成“结果未知”并消耗审批 token。
        409 => ErrorCode::Conflict,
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
    use wiremock::matchers::{body_json, header, method, path, query_param};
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
    async fn conflict_maps_to_conflict_and_is_not_retryable() {
        // 409 表示请求明确没有生效：绝不能当成“结果未知”，否则审批 token 会被误消耗。
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/listeners/http-c2/start"))
            .respond_with(ResponseTemplate::new(409).set_body_json(
                json!({"error": {"code": "listener_already_running", "message": "already running"}}),
            ))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_json("/api/v1/listeners/http-c2/start", &[]).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(!error.retryable);
        assert!(error.message.contains("already running"));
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

    #[tokio::test]
    async fn post_json_sends_body_and_parses_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/agents/1f/task"))
            .and(header("x-api-key", "test-token"))
            .and(body_json(json!({"CommandLine": "whoami"})))
            .respond_with(
                ResponseTemplate::new(202)
                    .set_body_json(json!({"agent_id": "1f", "task_id": "t1"})),
            )
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let value = client
            .post_json("/api/v1/agents/1f/task", &json!({"CommandLine": "whoami"}))
            .await
            .unwrap();
        assert_eq!(value["task_id"], "t1");
    }

    #[tokio::test]
    async fn put_json_uses_put_without_body() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/listeners/http-1/start"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "http-1"})))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let value = client.put_json("/api/v1/listeners/http-1/start").await.unwrap();
        assert_eq!(value["name"], "http-1");
    }

    #[tokio::test]
    async fn delete_json_forwards_query_parameters() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/agents/1f"))
            .and(query_param("force", "true"))
            .and(query_param("deregister_only", "false"))
            .respond_with(ResponseTemplate::new(202).set_body_json(json!({"queued_jobs": 1})))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let value = client
            .delete_json(
                "/api/v1/agents/1f",
                &[("force", "true".to_owned()), ("deregister_only", "false".to_owned())],
            )
            .await
            .unwrap();
        assert_eq!(value["queued_jobs"], 1);
    }

    #[tokio::test]
    async fn no_content_is_parsed_as_null() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/agents/1f/upload"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let value = client.post_json("/api/v1/agents/1f/upload", &json!({})).await.unwrap();
        assert!(value.is_null());
    }

    #[tokio::test]
    async fn get_bytes_keeps_declared_content_type() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/loot/abc"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(vec![0x89, 0x50, 0x4E, 0x47]),
            )
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let (bytes, mime) = client.get_bytes("/api/v1/loot/abc").await.unwrap();
        assert_eq!(bytes, vec![0x89, 0x50, 0x4E, 0x47]);
        assert_eq!(mime, "image/png");
    }

    #[tokio::test]
    async fn get_bytes_maps_status_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/loot/missing"))
            .respond_with(
                ResponseTemplate::new(404).set_body_string(r#"{"message":"no such loot"}"#),
            )
            .mount(&server)
            .await;

        let client = client_for(&server).await;
        let error = client.get_bytes("/api/v1/loot/missing").await.unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(error.message.contains("no such loot"));
    }

    #[test]
    fn sniff_binary_mime_only_recognizes_screenshots() {
        assert_eq!(sniff_binary_mime(&[0x89, 0x50, 0x4E, 0x47]), "image/png");
        assert_eq!(sniff_binary_mime(&[0x42, 0x4D, 0x00]), "image/bmp");
        assert_eq!(sniff_binary_mime(b"hello"), "application/octet-stream");
        assert_eq!(sniff_binary_mime(&[]), "application/octet-stream");
    }
}
