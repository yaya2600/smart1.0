//! MCP 传输层：stdio 子进程与远程 HTTP 两种实现。
//!
//! 为什么单独成文件：连接形态（子进程句柄 / HTTP 客户端）与业务状态
//! （服务器列表、工具缓存）生命周期不同。传输对象只管「一条 JSON-RPC
//! 消息怎么发出去、响应怎么收回来」，崩溃与清理策略留在上层 `client.rs`，
//! 这样单台服务器挂掉时只需要丢掉这一条连接。
//!
//! 协议版本固定 `2025-06-18`：MCP 的 initialize 必须声明版本，写死一处
//! 避免客户端与服务端各写一半。SSE 传输暂不支持，明确返回错误码而不是
//! 造一个半成品。

use std::collections::HashMap;
use std::future::Future;
use std::process::Stdio;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tracing::{debug, warn};

use super::config::{McpServerConfig, McpTransport};

/// MCP 协议版本；initialize 握手的 `protocolVersion` 字段用它。
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// JSON-RPC 版本；MCP 全链路固定 2.0。
const JSONRPC_VERSION: &str = "2.0";

/// 客户端名，出现在 initialize 的 `clientInfo.name`。
const CLIENT_NAME: &str = "SmartLink";

/// Streamable HTTP 的会话头；服务端在 initialize 响应里下发，后续请求必须回传。
const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";

/// 协议版本头；握手之后客户端应随每个请求声明所用版本。
const MCP_PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";

/// 单条 JSON-RPC 请求的默认超时（秒）。
///
/// 30 秒的来源：MCP 工具常见动作是本地命令或 API 调用，正常在数秒内返回；
/// 超过 30 秒通常意味着子进程卡死或远端不可达，继续等只会拖住整个 AI run。
pub const DEFAULT_MCP_TIMEOUT_SECS: u64 = 30;

/// 超时错误的稳定前缀；上层据此映射成 `ToolError::timeout`。
pub const MCP_ERROR_TIMEOUT: &str = "MCP_TIMEOUT";

/// 传输不支持的稳定错误码；SSE 走这里。
pub const MCP_UNSUPPORTED_TRANSPORT: &str = "MCP_UNSUPPORTED_TRANSPORT";

/// 错误串里正文的最大保留字符数；服务端回包可能很长，截断防止塞满界面。
const MAX_ERROR_BODY_CHARS: usize = 512;

/// MCP 单条响应/单行消息的字节上限：防止异常服务端返回超大正文耗尽进程内存。
const MAX_MCP_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// tools/list 分页上限；防止服务端返回永远不空的 nextCursor 把刷新拖死。
const MAX_TOOL_PAGES: usize = 10;

/// 一条已经建立好的 MCP 连接。
///
/// 用 enum 而不是 trait object：只有两种实现，且每个请求都要 `&mut self`
/// 串行写管道 / 发 POST；enum 让「一个连接同一时刻只处理一条请求」成为
/// 类型上的事实，不需要再引入 async trait 的 dyn 兼容问题。
pub enum Connection {
    /// 本地子进程，按行收发。
    ///
    /// Box 一层：StdioConnection 内含子进程句柄与双向管道，内联会让枚举整体 440 字节；
    /// 连接本身就长期待在堆上，多一层指针不增加运行期开销。
    Stdio(Box<StdioConnection>),
    /// 远程 HTTP，一条 POST 一条 JSON-RPC。
    Http(HttpConnection),
}

impl Connection {
    /// 按配置建立连接；`env` 是已经解出真实值的环境变量表。
    ///
    /// stdio 会立即 spawn 子进程，失败在调用点返回；http 只构造客户端，
    /// 真正的请求在 initialize 时发生。
    pub async fn connect(
        config: &McpServerConfig,
        env: HashMap<String, String>,
    ) -> Result<Self, String> {
        match config.transport {
            McpTransport::Stdio => {
                let command = config
                    .command
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| format!("MCP 服务器 `{}` 缺少 stdio command", config.name))?;
                Ok(Self::Stdio(Box::new(
                    StdioConnection::spawn(command, &config.args, &env).await?,
                )))
            }
            McpTransport::Http => Ok(Self::Http(HttpConnection::new(
                config
                    .url
                    .as_deref()
                    .ok_or_else(|| format!("MCP 服务器 `{}` 缺少 http url", config.name))?,
                &env,
            )?)),
            McpTransport::Sse => Err(format!(
                "{MCP_UNSUPPORTED_TRANSPORT}: MCP 服务器 `{}` 使用 SSE 传输，当前版本未实现；请改用 http 或 stdio",
                config.name
            )),
        }
    }

    /// initialize 握手；成功后服务端才允许 tools/list。
    pub async fn initialize(&mut self) -> Result<Value, String> {
        let params = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": CLIENT_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            },
        });
        let result = self.request("initialize", params).await?;
        // 握手完成后按协议补一条 initialized 通知；失败不致命，部分服务端
        // 不强制要求，但发了更兼容。
        if let Err(err) = self.notify("notifications/initialized", json!({})).await {
            debug!(error = %err, "MCP initialized 通知发送失败，继续");
        }
        Ok(result)
    }

    /// 拉取工具清单，自动跟随 nextCursor 分页。
    pub async fn list_tools(&mut self) -> Result<Vec<Value>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TOOL_PAGES {
            let params = match &cursor {
                Some(value) => json!({ "cursor": value }),
                None => json!({}),
            };
            let result = self.request("tools/list", params).await?;
            if let Some(items) = result.get("tools").and_then(Value::as_array) {
                tools.extend(items.iter().cloned());
            }
            cursor = result.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// 调用一个 MCP 工具；`tool` 是服务端自己的原始工具名，不带前缀。
    pub async fn call_tool(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        let params = json!({
            "name": tool,
            "arguments": args,
        });
        self.request("tools/call", params).await
    }

    /// 发一条请求并等待同 id 的响应；超时由这里统一施加。
    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        with_timeout(self.request_inner(method, params)).await
    }

    /// 发一条通知（无 id、不等响应）。
    pub async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        with_timeout(self.notify_inner(method, params)).await
    }

    /// 显式关闭连接：stdio 杀子进程并回收，http 无状态直接返回。
    pub async fn shutdown(&mut self) {
        if let Self::Stdio(stdio) = self {
            stdio.shutdown().await;
        }
    }

    async fn request_inner(&mut self, method: &str, params: Value) -> Result<Value, String> {
        match self {
            Self::Stdio(stdio) => stdio.request(method, params).await,
            Self::Http(http) => http.request(method, params).await,
        }
    }

    async fn notify_inner(&mut self, method: &str, params: Value) -> Result<(), String> {
        match self {
            Self::Stdio(stdio) => stdio.notify(method, params).await,
            Self::Http(http) => http.notify(method, params).await,
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // 兜底：只要连接被丢弃就发 kill 信号，避免子进程在后台残留。
        if let Self::Stdio(stdio) = self {
            let _ = stdio.child.start_kill();
        }
    }
}

/// 给任意请求套统一超时。
async fn with_timeout<T>(future: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    match tokio::time::timeout(Duration::from_secs(DEFAULT_MCP_TIMEOUT_SECS), future).await {
        Ok(result) => result,
        Err(_) => {
            Err(format!("{MCP_ERROR_TIMEOUT}: MCP 请求超过 {DEFAULT_MCP_TIMEOUT_SECS} 秒未返回"))
        }
    }
}

/// 从 JSON-RPC 信封里取 result；`error` 字段直接转成失败。
fn extract_result(envelope: Value) -> Result<Value, String> {
    if let Some(error) = envelope.get("error") {
        return Err(format!(
            "MCP_RPC_ERROR: {}",
            truncate(&crate::redact::redact(&error.to_string()))
        ));
    }
    Ok(envelope.get("result").cloned().unwrap_or(Value::Null))
}

/// 截断错误正文，避免一整段 HTML / 日志塞进界面。
fn truncate(text: &str) -> String {
    let mut out: String = text.chars().take(MAX_ERROR_BODY_CHARS).collect();
    if text.chars().count() > MAX_ERROR_BODY_CHARS {
        out.push_str("…（已截断）");
    }
    out
}

// ─── stdio ──────────────────────────────────────────────────────────────────

/// 本地子进程连接。
pub struct StdioConnection {
    /// 子进程句柄；Drop / shutdown 时用来发 kill 与回收。
    child: Child,
    /// 写端；每行一条 JSON-RPC 消息。
    stdin: ChildStdin,
    /// 读端；用 BufReader 按行切分。
    reader: BufReader<ChildStdout>,
    /// 下一个请求 id；单调递增，响应按 id 匹配。
    next_id: i64,
}

impl StdioConnection {
    /// 启动子进程并接管 stdin / stdout。
    ///
    /// stderr 直接丢弃：GUI 进程没有控制台，管道不读会写满阻塞子进程；
    /// 需要排障时由服务端自己写日志文件。
    async fn spawn(
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
    ) -> Result<Self, String> {
        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (key, value) in env {
            cmd.env(key, value);
        }
        let mut child =
            cmd.spawn().map_err(|err| format!("MCP 子进程 `{command}` 启动失败: {err}"))?;
        let stdin = child.stdin.take().ok_or_else(|| "MCP 子进程 stdin 不可用".to_owned())?;
        let stdout = child.stdout.take().ok_or_else(|| "MCP 子进程 stdout 不可用".to_owned())?;
        debug!(command, args = ?args, "MCP stdio 子进程已启动");
        Ok(Self { child, stdin, reader: BufReader::new(stdout), next_id: 1 })
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let payload = json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_line(&payload).await?;
        loop {
            let line = self.read_line().await?;
            let Ok(envelope) = serde_json::from_str::<Value>(&line) else {
                // 非 JSON 输出（服务端日志混进 stdout）直接跳过。
                continue;
            };
            if envelope.get("id").and_then(Value::as_i64) != Some(id) {
                // 服务端主动通知或其它请求的响应；当前单请求串行模型下忽略。
                continue;
            }
            return extract_result(envelope);
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": JSONRPC_VERSION,
            "method": method,
            "params": params,
        });
        self.write_line(&payload).await
    }

    async fn write_line(&mut self, payload: &Value) -> Result<(), String> {
        let mut line =
            serde_json::to_string(payload).map_err(|err| format!("MCP 请求序列化失败: {err}"))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|err| format!("MCP 子进程写入失败: {err}"))?;
        self.stdin.flush().await.map_err(|err| format!("MCP 子进程刷新失败: {err}"))
    }

    async fn read_line(&mut self) -> Result<String, String> {
        loop {
            let mut line: Vec<u8> = Vec::new();
            loop {
                let available = self
                    .reader
                    .fill_buf()
                    .await
                    .map_err(|err| format!("MCP 子进程读取失败: {err}"))?;
                if available.is_empty() {
                    if line.is_empty() {
                        return Err("MCP 子进程已关闭 stdout（进程退出或崩溃）".to_owned());
                    }
                    break;
                }
                let (take, saw_newline) = match available.iter().position(|byte| *byte == b'\n') {
                    Some(position) => (position + 1, true),
                    None => (available.len(), false),
                };
                if line.len() + take > MAX_MCP_MESSAGE_BYTES {
                    return Err(format!("MCP 子进程输出单行超过 {MAX_MCP_MESSAGE_BYTES} 字节上限"));
                }
                line.extend_from_slice(&available[..take]);
                self.reader.consume(take);
                if saw_newline {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&line);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_owned());
            }
        }
    }

    async fn shutdown(&mut self) {
        let _ = self.child.start_kill();
        if let Err(err) = self.child.wait().await {
            warn!(error = %err, "MCP 子进程回收失败");
        }
    }
}

// ─── http ──────────────────────────────────────────────────────────────────

/// 远程 HTTP 连接。
pub struct HttpConnection {
    /// 复用一个客户端，保持连接池与 TLS 会话。
    client: reqwest::Client,
    /// 目标地址；每次请求 POST 到这里。
    url: String,
    /// 固定请求头；目前只有可选的 Authorization。
    headers: reqwest::header::HeaderMap,
    /// 服务端下发的会话 ID；None 表示还没握手或服务端不要求。
    session_id: Option<String>,
    /// 下一个请求 id。
    next_id: i64,
}

impl HttpConnection {
    /// 构造客户端；`env` 里的 `Authorization` 会作为请求头带给服务端。
    fn new(url: &str, env: &HashMap<String, String>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(DEFAULT_MCP_TIMEOUT_SECS))
            .build()
            .map_err(|err| format!("MCP HTTP 客户端构造失败: {err}"))?;
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(value) = env.get("Authorization") {
            let header = reqwest::header::HeaderValue::from_str(value)
                .map_err(|err| format!("MCP HTTP Authorization 头非法: {err}"))?;
            headers.insert(reqwest::header::AUTHORIZATION, header);
        }
        Ok(Self { client, url: url.to_owned(), headers, session_id: None, next_id: 1 })
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let payload = json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "method": method,
            "params": params,
        });
        let (content_type, body) = self.post(&payload).await?;
        let envelope = if content_type.contains("text/event-stream") {
            parse_sse_body(&body, id)?
        } else {
            serde_json::from_str::<Value>(&body)
                .map_err(|err| format!("MCP HTTP 响应不是合法 JSON: {err}"))?
        };
        extract_result(envelope)
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": JSONRPC_VERSION,
            "method": method,
            "params": params,
        });
        let _ = self.post(&payload).await?;
        Ok(())
    }

    /// POST 一条消息，返回 `(content-type, body)`。
    async fn post(&mut self, payload: &Value) -> Result<(String, String), String> {
        // 每次请求都带协议版本头：握手之后服务端可能据此拒绝声明不一致的请求。
        let mut request = self
            .client
            .post(&self.url)
            .headers(self.headers.clone())
            .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
            .header(
                reqwest::header::HeaderName::from_static(MCP_PROTOCOL_VERSION_HEADER),
                MCP_PROTOCOL_VERSION,
            );
        // 会话 ID 只在 initialize 响应头里下发一次；后续请求必须原样回传，
        // 否则服务端把每条请求都当新会话，tools/list 拿不到已建立的状态。
        if let Some(session_id) = &self.session_id {
            request = request.header(
                reqwest::header::HeaderName::from_static(MCP_SESSION_ID_HEADER),
                session_id.clone(),
            );
        }
        let response = request
            .json(payload)
            .send()
            .await
            .map_err(|err| format!("MCP HTTP 请求失败: {err}"))?;
        if let Some(session_id) = response
            .headers()
            .get(reqwest::header::HeaderName::from_static(MCP_SESSION_ID_HEADER))
            .and_then(|value| value.to_str().ok())
        {
            self.session_id = Some(session_id.to_owned());
        }
        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        // 按块读取并限制总字节数，避免异常 MCP 服务端返回超大正文耗尽内存。
        let mut body_bytes: Vec<u8> = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| format!("MCP HTTP 响应读取失败: {err}"))?;
            if body_bytes.len() + chunk.len() > MAX_MCP_MESSAGE_BYTES {
                return Err(format!("MCP HTTP 响应超过 {MAX_MCP_MESSAGE_BYTES} 字节上限"));
            }
            body_bytes.extend_from_slice(&chunk);
        }
        let body = String::from_utf8_lossy(&body_bytes).into_owned();
        if !status.is_success() {
            return Err(format!(
                "MCP_HTTP_STATUS: {status} {}",
                truncate(&crate::redact::redact(&body))
            ));
        }
        Ok((content_type, body))
    }
}

/// 从 SSE 正文里找 id 匹配的 JSON-RPC 消息。
///
/// 部分 Streamable HTTP 服务端会用 `text/event-stream` 回单条响应；
/// 这里按 SSE 规范拼接 data 行，遇到空行提交一个事件。
fn parse_sse_body(body: &str, id: i64) -> Result<Value, String> {
    let mut data = String::new();
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            let rest = rest.strip_prefix(' ').unwrap_or(rest);
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest);
        } else if line.trim().is_empty() && !data.is_empty() {
            if let Ok(envelope) = serde_json::from_str::<Value>(&data)
                && envelope.get("id").and_then(Value::as_i64) == Some(id)
            {
                return extract_result(envelope);
            }
            data.clear();
        }
    }
    if !data.is_empty()
        && let Ok(envelope) = serde_json::from_str::<Value>(&data)
        && envelope.get("id").and_then(Value::as_i64) == Some(id)
    {
        return extract_result(envelope);
    }
    Err(format!("MCP SSE 响应中没有 id={id} 的消息"))
}
