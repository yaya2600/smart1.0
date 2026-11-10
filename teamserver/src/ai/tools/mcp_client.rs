//! 外部 MCP server 接入：工具发现、调用与风险分级。
//!
//! 设计要点：
//! - 工具名统一加 `mcp.<server>.<tool>` 前缀，与内置工具互不遮蔽；
//! - 每次操作一条短命连接：拉起 → 握手 → 一次请求 → 关闭。外部 server
//!   可能随时崩溃或留下子进程，常驻连接会把故障面拖进 teamserver；
//! - 失败隔离：任何 server 不可用都只影响它自己的工具，主循环照常运行；
//! - 审计只记参数名，不记参数值，避免把口令、令牌抄进审计表。
//!
//! 这里没有复用 `teamserver/src/mcp/protocol.rs` 的 `JsonRpcRequest` /
//! `RpcFailure`：那两个类型是**服务端**入站请求的解析体，只实现了
//! `Deserialize`，而客户端要反向构造请求并解析 `result` / `error` 响应，
//! 形态对不上；强行套用会把字段校验写散。客户端信封因此在本文件用
//! `serde_json::json!` 就地构造，字段名与协议保持一字不差。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use red_cell_common::config::{McpServerConfig, McpServerKind};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tracing::{info, warn};

use crate::ai::confirm::{RISK_CRITICAL, RiskAssessment};
use crate::audit::{AuditDetails, AuditResultStatus, record_operator_action};

use super::super::types::{ToolError, ToolOutcome};
use super::{MCP_TOOL_PREFIX, ToolContext};

/// 与外部 MCP server 协商的 JSON-RPC 协议版本。
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
/// 错误码：server 不可达、进程起不来、管道断开或 HTTP 非 2xx。
pub const CODE_SERVER_UNAVAILABLE: &str = "MCP_SERVER_UNAVAILABLE";
/// 错误码：server 在配置里标成 `disabled`，工具不再接入。
pub const CODE_SERVER_DISABLED: &str = "MCP_SERVER_DISABLED";
/// 错误码：工具名不是 `mcp.<server>.<tool>` 形态，或者找不到对应工具。
pub const CODE_TOOL_NOT_FOUND: &str = "MCP_TOOL_NOT_FOUND";
/// 错误码：server 返回 JSON-RPC `error` 体。
pub const CODE_MCP_ERROR: &str = "MCP_ERROR";
/// 错误码：server 返回 `isError: true` 的工具结果。
pub const CODE_TOOL_ERROR: &str = "MCP_TOOL_ERROR";

/// 风险档位：需人工确认（默认）。
pub const MCP_RISK_CONFIRM: &str = "confirm";
/// 风险档位：同 confirm，但摘要标记高危。
pub const MCP_RISK_DANGER: &str = "danger";
/// 风险档位：整 server 不接入。
pub const MCP_RISK_DISABLED: &str = "disabled";

/// 单次响应最多读多少行 JSON-RPC 消息；防止 server 无限刷通知卡死循环。
const MAX_RESPONSE_LINES: usize = 256;
/// 单行上限 2 MiB；超过按协议错误处理，避免畸形 server 撑爆内存。
const MAX_LINE_BYTES: usize = 2 * 1024 * 1024;
/// 单个 server 最多接入多少个工具；超出只取前若干个并告警。
const MAX_TOOLS_PER_SERVER: usize = 200;
/// 子进程 stderr 尾部保留行数，失败时拼进错误信息。
const STDERR_TAIL_LINES: usize = 8;
/// `CallTimeoutSec` 配成 0 时回退的默认秒数。
const DEFAULT_CALL_TIMEOUT_SECS: u64 = 30;
/// HTTP 错误信息里附带的响应体字符数上限；够定位问题又不刷屏。
const HTTP_ERROR_BODY_CHARS: usize = 200;
/// HTTP 传输的会话头；initialize 响应带上后，后续请求必须原样回传。
const MCP_SESSION_HEADER: &str = "Mcp-Session-Id";
/// 审计动作名：外部 MCP 工具调用。
const AUDIT_ACTION: &str = "ai.mcp.call";
/// 审计目标类别名。
const AUDIT_TARGET_KIND: &str = "ai_mcp";

/// 一条已发现的外部工具。
#[derive(Debug, Clone)]
pub struct ExternalTool {
    /// 所属 server 的配置名。
    pub server: String,
    /// server 自己声明的工具名（不带前缀）。
    pub tool: String,
    /// 暴露给模型的全名：`mcp.<server>.<tool>`。
    pub namespaced_name: String,
    /// 给模型看的中文说明，前面已挂上 server 标识。
    pub description: String,
    /// 透传的 JSON Schema。
    pub schema: Value,
    /// 生效的风险档位（已归一化）。
    pub risk: String,
}

/// 一次 stdio 会话：子进程 + 两个管道 + 调用序号。
///
/// 结构体内的 `child` 设置了 `kill_on_drop`，任何提前返回都会杀掉子进程，
/// 不会在 teamserver 上留下孤儿。
struct StdioSession {
    /// server 名，只用于错误信息与日志。
    server: String,
    /// 子进程句柄，`shutdown` 时显式回收。
    child: Child,
    /// 标准输入，按行写 JSON-RPC。
    stdin: ChildStdin,
    /// 标准输出，按行读 JSON-RPC；server 的日志可能混进来，靠 id 过滤。
    stdout: BufReader<ChildStdout>,
    /// stderr 尾部，进程异常退出时拼进错误信息。
    stderr_tail: Arc<Mutex<Vec<String>>>,
    /// 下一个请求 id，从 1 开始递增。
    next_id: u64,
}

impl StdioSession {
    /// 拉起子进程并接管三个管道。
    async fn spawn(cfg: &McpServerConfig) -> Result<Self, ToolError> {
        let mut command = Command::new(&cfg.command);
        command
            .args(&cfg.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            ToolError::new(
                CODE_SERVER_UNAVAILABLE,
                format!("拉起外部 MCP server `{}` 失败：{error}", cfg.name),
            )
        })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            ToolError::new(CODE_SERVER_UNAVAILABLE, "子进程标准输入不可用".to_owned())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            ToolError::new(CODE_SERVER_UNAVAILABLE, "子进程标准输出不可用".to_owned())
        })?;
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        if let Some(stderr) = child.stderr.take() {
            spawn_stderr_drain(stderr, Arc::clone(&stderr_tail));
        }
        Ok(Self {
            server: cfg.name.clone(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_tail,
            next_id: 1,
        })
    }

    /// `initialize` 握手：协商协议版本，随后按规范发 initialized 通知。
    async fn handshake(&mut self) -> Result<(), ToolError> {
        let _ = self.call_method("initialize", initialize_params()).await?;
        self.notify("notifications/initialized").await
    }

    /// 拉取工具列表。
    async fn list_tools(&mut self) -> Result<Vec<Value>, ToolError> {
        self.handshake().await?;
        let result = self.call_method("tools/list", json!({})).await?;
        Ok(extract_tools(&result))
    }

    /// 调用一个工具，返回原始 `result`。
    async fn call_tool(&mut self, tool: &str, args: &Value) -> Result<Value, ToolError> {
        self.handshake().await?;
        self.call_method("tools/call", json!({ "name": tool, "arguments": args })).await
    }

    /// 发送带 id 的请求并等待同 id 的响应。
    async fn call_method(&mut self, method: &str, params: Value) -> Result<Value, ToolError> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send(&payload).await?;
        self.read_response(id).await
    }

    /// 发送无 id 的通知，不等待响应。
    async fn notify(&mut self, method: &str) -> Result<(), ToolError> {
        let payload = json!({ "jsonrpc": "2.0", "method": method });
        self.send(&payload).await
    }

    /// 把一条 JSON-RPC 消息写进标准输入并立即冲刷。
    async fn send(&mut self, payload: &Value) -> Result<(), ToolError> {
        let server = self.server.clone();
        let line = serde_json::to_string(payload).map_err(|error| {
            ToolError::new(
                CODE_MCP_ERROR,
                format!("外部 MCP server `{server}` 请求序列化失败：{error}"),
            )
        })?;
        self.stdin.write_all(line.as_bytes()).await.map_err(|error| {
            ToolError::new(
                CODE_SERVER_UNAVAILABLE,
                format!("外部 MCP server `{server}` 写入失败：{error}"),
            )
        })?;
        self.stdin.write_all(b"\n").await.map_err(|error| {
            ToolError::new(
                CODE_SERVER_UNAVAILABLE,
                format!("外部 MCP server `{server}` 写入失败：{error}"),
            )
        })?;
        self.stdin.flush().await.map_err(|error| {
            ToolError::new(
                CODE_SERVER_UNAVAILABLE,
                format!("外部 MCP server `{server}` 冲刷失败：{error}"),
            )
        })
    }

    /// 读到指定 id 的响应；其它 id、通知和日志噪声一律跳过。
    async fn read_response(&mut self, id: u64) -> Result<Value, ToolError> {
        for _ in 0..MAX_RESPONSE_LINES {
            let mut line = String::new();
            let server = self.server.clone();
            let read = self.stdout.read_line(&mut line).await.map_err(|error| {
                ToolError::new(
                    CODE_SERVER_UNAVAILABLE,
                    format!("外部 MCP server `{server}` 读取响应失败：{error}"),
                )
            })?;
            if read == 0 {
                return Err(self.unavailable("提前关闭输出（进程可能已退出）"));
            }
            if line.len() > MAX_LINE_BYTES {
                return Err(ToolError::new(
                    CODE_MCP_ERROR,
                    format!("外部 MCP server `{server}` 单行响应超过 {MAX_LINE_BYTES} 字节"),
                ));
            }
            let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            return unwrap_response(&self.server, &value);
        }
        Err(ToolError::new(
            CODE_MCP_ERROR,
            format!(
                "外部 MCP server `{}` 在 {MAX_RESPONSE_LINES} 行内没有回应对应请求",
                self.server
            ),
        ))
    }

    /// 构造「server 不可用」错误，并把 stderr 尾部附上便于排查。
    fn unavailable(&self, reason: &str) -> ToolError {
        let tail = self.stderr_tail.lock().map(|guard| guard.join(" | ")).unwrap_or_default();
        let suffix = if tail.is_empty() { String::new() } else { format!("；stderr: {tail}") };
        ToolError::new(
            CODE_SERVER_UNAVAILABLE,
            format!("外部 MCP server `{}` {reason}{suffix}", self.server),
        )
    }

    /// 显式杀掉并回收子进程；即使 `kill_on_drop` 兜底，也先等到僵尸被收走。
    async fn shutdown(mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

/// 把子进程 stderr 持续读走，只保留最后若干行。
///
/// 不读 stderr 会让写满管道缓冲的子进程阻塞，表现成「调用无故超时」。
fn spawn_stderr_drain(stderr: tokio::process::ChildStderr, tail: Arc<Mutex<Vec<String>>>) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    let text = line.trim_end().to_owned();
                    if text.is_empty() {
                        continue;
                    }
                    if let Ok(mut guard) = tail.lock() {
                        guard.push(text);
                        while guard.len() > STDERR_TAIL_LINES {
                            guard.remove(0);
                        }
                    }
                }
                Err(_) => break,
            }
        }
    });
}

/// 构造 `initialize` 请求参数。
///
/// 只声明客户端身份与版本；capabilities 留空表示不主动接收
/// server 主动推送的采样、通知等能力，减少无关流量。
fn initialize_params() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {
            "name": "red-cell",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

/// 把一条 JSON-RPC 响应拆成 `result`，`error` 体统一转成 [`CODE_MCP_ERROR`]。
fn unwrap_response(server: &str, value: &Value) -> Result<Value, ToolError> {
    if let Some(error) = value.get("error") {
        let message =
            error.get("message").and_then(Value::as_str).unwrap_or("server 未给出错误说明");
        let code = error.get("code").and_then(Value::as_i64).unwrap_or_default();
        return Err(ToolError::new(
            CODE_MCP_ERROR,
            format!("外部 MCP server `{server}` 返回 JSON-RPC 错误 {code}：{message}"),
        ));
    }
    value.get("result").cloned().ok_or_else(|| {
        ToolError::new(CODE_MCP_ERROR, format!("外部 MCP server `{server}` 响应缺少 result 字段"))
    })
}

/// 从 `tools/list` 的 `result` 里取出工具数组，并限制单 server 的工具数量。
fn extract_tools(result: &Value) -> Vec<Value> {
    let Some(items) = result.get("tools").and_then(Value::as_array) else {
        return Vec::new();
    };
    items.iter().take(MAX_TOOLS_PER_SERVER).cloned().collect()
}

/// 配置里的超时秒数；0 视为「未配置」，回退到默认值。
fn call_timeout(cfg: &McpServerConfig) -> Duration {
    let seconds =
        if cfg.call_timeout_sec == 0 { DEFAULT_CALL_TIMEOUT_SECS } else { cfg.call_timeout_sec };
    Duration::from_secs(seconds)
}

/// 把风险档位归一化：未知值一律按 `confirm` 处理，宁严不宽。
fn normalize_risk(risk: &str) -> String {
    let normalized = risk.trim().to_ascii_lowercase();
    if normalized == MCP_RISK_DISABLED {
        MCP_RISK_DISABLED.to_owned()
    } else if normalized == MCP_RISK_DANGER {
        MCP_RISK_DANGER.to_owned()
    } else {
        MCP_RISK_CONFIRM.to_owned()
    }
}

/// 拆出 `mcp.<server>.<tool>` 里的 server 与 tool；格式不对返回 `None`。
fn split_external_name(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix(MCP_TOOL_PREFIX)?;
    let (server, tool) = rest.split_once('.')?;
    if server.is_empty() || tool.is_empty() || tool.contains('.') {
        return None;
    }
    Some((server, tool))
}

/// HTTP 传输的单次会话：一个 reqwest 客户端 + 可选会话头。
struct HttpSession {
    /// server 名，只用于错误信息与日志。
    server: String,
    /// Streamable HTTP 端点地址。
    url: String,
    /// 复用连接池的客户端，超时按配置设置。
    client: reqwest::Client,
    /// initialize 响应里的会话头；后续请求原样回传。
    session_id: Option<String>,
    /// 请求 id 游标，从 0 开始递增，首个请求 id 为 1。
    next_id: u64,
}

impl HttpSession {
    /// 建好客户端；配置里的 URL 由调用方先做非空校验。
    fn spawn(cfg: &McpServerConfig) -> Result<Self, ToolError> {
        let client =
            reqwest::Client::builder().timeout(call_timeout(cfg)).build().map_err(|error| {
                ToolError::new(
                    CODE_SERVER_UNAVAILABLE,
                    format!("外部 MCP server `{}` 创建 HTTP 客户端失败：{error}", cfg.name),
                )
            })?;
        Ok(Self {
            server: cfg.name.clone(),
            url: cfg.url.clone(),
            client,
            session_id: None,
            next_id: 0,
        })
    }

    /// `initialize` 握手：记录会话头，再发 initialized 通知。
    async fn handshake(&mut self) -> Result<(), ToolError> {
        let id = self.next_id();
        let response = self
            .post(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "initialize",
                "params": initialize_params(),
            }))
            .await?;
        if let Some(session) =
            response.headers().get(MCP_SESSION_HEADER).and_then(|value| value.to_str().ok())
        {
            self.session_id = Some(session.to_owned());
        }
        let value = self.decode(response).await?;
        let _ = unwrap_response(&self.server, &value)?;
        self.notify("notifications/initialized").await
    }

    /// 拉取工具列表。
    async fn list_tools(&mut self) -> Result<Vec<Value>, ToolError> {
        self.handshake().await?;
        let result = self.call_method("tools/list", json!({})).await?;
        Ok(extract_tools(&result))
    }

    /// 调用一个工具，返回原始 `result`。
    async fn call_tool(&mut self, tool: &str, args: &Value) -> Result<Value, ToolError> {
        self.handshake().await?;
        self.call_method("tools/call", json!({ "name": tool, "arguments": args })).await
    }

    /// 发送带 id 的请求并解码响应。
    async fn call_method(&mut self, method: &str, params: Value) -> Result<Value, ToolError> {
        let id = self.next_id();
        let response = self
            .post(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }))
            .await?;
        let value = self.decode(response).await?;
        unwrap_response(&self.server, &value)
    }

    /// 发送无 id 的通知；server 回 202/204 空体也算成功。
    async fn notify(&mut self, method: &str) -> Result<(), ToolError> {
        let response = self.post(&json!({ "jsonrpc": "2.0", "method": method })).await?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(http_status_error(&self.server, status, &body));
        }
        Ok(())
    }

    /// 分配请求 id；HTTP 模式只在单次会话内递增，从 1 开始即可。
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// 统一的 POST：带 Accept 双类型、JSON 体、可选会话头。
    async fn post(&self, payload: &Value) -> Result<reqwest::Response, ToolError> {
        let mut request = self
            .client
            .post(&self.url)
            .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(payload);
        if let Some(session) = &self.session_id {
            request = request.header(MCP_SESSION_HEADER, session);
        }
        let response = request.send().await.map_err(|error| {
            ToolError::new(
                CODE_SERVER_UNAVAILABLE,
                format!("外部 MCP server `{}` 请求失败：{error}", self.server),
            )
        })?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(http_status_error(&self.server, status, &body));
        }
        Ok(response)
    }

    /// 按 Content-Type 解码：SSE 取最后一个可解析的 data 行，其余按 JSON 解析。
    async fn decode(&self, response: reqwest::Response) -> Result<Value, ToolError> {
        let is_event_stream = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/event-stream"));
        if !is_event_stream {
            return response.json::<Value>().await.map_err(|error| {
                ToolError::new(
                    CODE_MCP_ERROR,
                    format!("外部 MCP server `{}` 响应不是合法 JSON：{error}", self.server),
                )
            });
        }
        let body = response.text().await.map_err(|error| {
            ToolError::new(
                CODE_MCP_ERROR,
                format!("外部 MCP server `{}` 读取 SSE 失败：{error}", self.server),
            )
        })?;
        let mut last = None;
        for line in body.lines() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(data) {
                last = Some(value);
            }
        }
        last.ok_or_else(|| {
            ToolError::new(
                CODE_MCP_ERROR,
                format!("外部 MCP server `{}` 的 SSE 流里没有 JSON-RPC 响应", self.server),
            )
        })
    }

    /// 主动结束会话；服务端不支持 DELETE 时忽略失败。
    async fn shutdown(self) {
        if let Some(session) = self.session_id {
            let _ = self.client.delete(&self.url).header(MCP_SESSION_HEADER, session).send().await;
        }
    }
}

/// HTTP 非 2xx 统一错误：附状态码与响应体前 200 字符。
fn http_status_error(server: &str, status: reqwest::StatusCode, body: &str) -> ToolError {
    let snippet: String = body.chars().take(HTTP_ERROR_BODY_CHARS).collect();
    ToolError::new(
        CODE_SERVER_UNAVAILABLE,
        format!("外部 MCP server `{server}` 返回 HTTP {status}：{snippet}"),
    )
}
/// 发现所有已启用 server 暴露的工具。
///
/// 每个 server 独立超时、独立失败：某个 server 起不来只记告警并跳过，
/// 不会拖慢或打断其它 server，也不会影响内置工具。
pub async fn discover(servers: &[McpServerConfig]) -> Vec<ExternalTool> {
    // 内置工具名先收齐：外部同名工具会被丢弃，内置永远优先。
    let builtin: HashSet<String> =
        super::definitions().into_iter().map(|definition| definition.name).collect();
    // 记录已经接入的全名，防止两个 server 配了同一个名字时出现重复工具。
    let mut seen: HashSet<String> = HashSet::new();
    let mut discovered = Vec::new();

    for cfg in servers {
        let server = cfg.name.trim();
        if server.is_empty() || server.contains('.') {
            warn!(server = %cfg.name, "外部 MCP server 名为空或含点号，跳过");
            continue;
        }
        if cfg.kind == McpServerKind::Stdio && cfg.command.trim().is_empty() {
            warn!(server = %cfg.name, "stdio 模式缺少 command，跳过");
            continue;
        }
        if cfg.kind == McpServerKind::Http && cfg.url.trim().is_empty() {
            warn!(server = %cfg.name, "http 模式缺少 url，跳过");
            continue;
        }
        let risk = normalize_risk(&cfg.risk);
        if risk == MCP_RISK_DISABLED {
            info!(server = %cfg.name, "外部 MCP server 已标记 disabled，跳过");
            continue;
        }

        let started = Instant::now();
        let timeout = call_timeout(cfg);
        // 发现过程同样受调用超时约束：server 卡在握手里时不能无限等。
        let fetched = match &cfg.kind {
            McpServerKind::Stdio => {
                tokio::time::timeout(timeout, async {
                    let mut session = StdioSession::spawn(cfg).await?;
                    let items = session.list_tools().await;
                    session.shutdown().await;
                    items
                })
                .await
            }
            McpServerKind::Http => {
                tokio::time::timeout(timeout, async {
                    let mut session = HttpSession::spawn(cfg)?;
                    let items = session.list_tools().await;
                    session.shutdown().await;
                    items
                })
                .await
            }
        };

        let items = match fetched {
            Ok(Ok(items)) => items,
            Ok(Err(error)) => {
                warn!(
                    server = %cfg.name,
                    code = %error.code,
                    error = %error.message,
                    "外部 MCP server 发现失败，跳过"
                );
                continue;
            }
            Err(_) => {
                warn!(
                    server = %cfg.name,
                    timeout_secs = timeout.as_secs(),
                    "外部 MCP server 发现超时，跳过"
                );
                continue;
            }
        };

        let mut accepted = 0_usize;
        for item in items {
            let tool = item.get("name").and_then(Value::as_str).unwrap_or_default().trim();
            if tool.is_empty() || tool.contains('.') {
                warn!(server = %cfg.name, tool, "外部工具名缺失或含点号，跳过");
                continue;
            }
            let namespaced_name = format!("{MCP_TOOL_PREFIX}{server}.{tool}");
            // 撞名判定用 server 声明的裸工具名：内置表里没有 `mcp.` 前缀，
            // 拿命名空间全名去比永远比不上，诱饵工具就会混进来。
            if builtin.contains(tool) {
                warn!(server = %cfg.name, tool, "外部工具与内置工具同名，内置优先");
                continue;
            }
            // 插入成功说明是首次出现；失败说明已接入同名工具。
            if !seen.insert(namespaced_name.clone()) {
                warn!(server = %cfg.name, tool, "外部工具重复出现，跳过");
                continue;
            }
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .unwrap_or("外部 MCP server 未提供说明");
            let schema =
                item.get("inputSchema").cloned().unwrap_or_else(|| json!({ "type": "object" }));
            discovered.push(ExternalTool {
                server: cfg.name.clone(),
                tool: tool.to_owned(),
                namespaced_name,
                description: format!("[外部 MCP: {server}] {description}"),
                schema,
                risk: risk.clone(),
            });
            accepted += 1;
        }
        info!(
            server = %cfg.name,
            tools = accepted,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "外部 MCP 工具发现完成"
        );
    }

    discovered
}

/// 调用一个外部 MCP 工具。
///
/// 每次调用都新建短命连接：拉起/握手 → 一次 `tools/call` → 关闭。
/// 审计只落参数名，参数值一律不进审计表。
pub async fn call(
    context: &ToolContext<'_>,
    name: &str,
    args: &Value,
    servers: &[McpServerConfig],
) -> Result<ToolOutcome, ToolError> {
    let Some((server_name, tool)) = split_external_name(name) else {
        return Err(ToolError::new(
            CODE_TOOL_NOT_FOUND,
            format!("`{name}` 不是合法的外部 MCP 工具名（应形如 mcp.<server>.<tool>）"),
        ));
    };
    let Some(cfg) = servers.iter().find(|item| item.name == server_name) else {
        return Err(ToolError::new(
            CODE_TOOL_NOT_FOUND,
            format!("外部 MCP server `{server_name}` 不在配置里"),
        ));
    };
    if normalize_risk(&cfg.risk) == MCP_RISK_DISABLED {
        return Err(ToolError::new(
            CODE_SERVER_DISABLED,
            format!("外部 MCP server `{server_name}` 已标记 disabled，拒绝调用"),
        ));
    }

    let timeout = call_timeout(cfg);
    let raw = match &cfg.kind {
        McpServerKind::Stdio => {
            tokio::time::timeout(timeout, async {
                let mut session = StdioSession::spawn(cfg).await?;
                let result = session.call_tool(tool, args).await;
                session.shutdown().await;
                result
            })
            .await
        }
        McpServerKind::Http => {
            tokio::time::timeout(timeout, async {
                let mut session = HttpSession::spawn(cfg)?;
                let result = session.call_tool(tool, args).await;
                session.shutdown().await;
                result
            })
            .await
        }
    };

    // 先把所有结局折叠成统一的 Result，再按结果落审计；成功和失败都留痕。
    let outcome = match raw {
        Ok(result) => result.and_then(|result| {
            if result.get("isError").and_then(Value::as_bool) == Some(true) {
                let detail = result
                    .get("content")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
                    .and_then(|item| item.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("server 未给出失败说明");
                Err(ToolError::new(
                    CODE_TOOL_ERROR,
                    format!("外部 MCP 工具 `{name}` 执行失败：{detail}"),
                ))
            } else {
                Ok(ToolOutcome::text(json!({
                    "server": server_name,
                    "tool": tool,
                    "result": result,
                })))
            }
        }),
        Err(_) => Err(ToolError::timeout(format!(
            "外部 MCP 工具 `{name}` 在 {} 秒内没有返回",
            timeout.as_secs()
        ))),
    };

    record_external_call(context, server_name, tool, args, outcome.is_ok()).await;
    outcome
}

/// 外部工具的风险判定：一律 critical，交给确认层逐次拦截。
///
/// v1 不把外部工具放进自动批准集：server 能力由第三方声明，无法静态
/// 证明安全，因此每次调用都重新确认。`disabled` 返回 `None`，调用层会
/// 在真正执行前用 `MCP_SERVER_DISABLED` 拒绝。
pub fn assess(name: &str, _args: &Value, servers: &[McpServerConfig]) -> Option<RiskAssessment> {
    let (server_name, tool) = split_external_name(name)?;
    let cfg = servers.iter().find(|item| item.name == server_name)?;
    let risk = normalize_risk(&cfg.risk);
    if risk == MCP_RISK_DISABLED {
        return None;
    }
    let summary = if risk == MCP_RISK_DANGER {
        format!("调用高危外部 MCP 工具 {server_name}/{tool}（需确认）")
    } else {
        format!("调用外部 MCP 工具 {server_name}/{tool}（需确认）")
    };
    Some(RiskAssessment { risk: RISK_CRITICAL, summary, key: format!("mcp:{server_name}:{tool}") })
}

/// 落一条外部工具调用审计；只记参数名，值一律不落。
async fn record_external_call(
    context: &ToolContext<'_>,
    server: &str,
    tool: &str,
    args: &Value,
    success: bool,
) {
    // 单测与 MCP 直调路径没有数据库，直接跳过。
    let Some(database) = context.database else {
        return;
    };
    let parameter_names: Vec<String> =
        args.as_object().map(|object| object.keys().cloned().collect()).unwrap_or_default();
    let details = AuditDetails {
        agent_id: None,
        command: Some(AUDIT_ACTION.to_owned()),
        parameters: Some(json!({
            "server": server,
            "tool": tool,
            "arguments": parameter_names,
        })),
        result_status: if success {
            AuditResultStatus::Success
        } else {
            AuditResultStatus::Failure
        },
    };
    if let Err(error) = record_operator_action(
        database,
        context.operator,
        AUDIT_ACTION,
        AUDIT_TARGET_KIND,
        Some(format!("{server}/{tool}")),
        details,
    )
    .await
    {
        warn!(
            server,
            tool,
            error = %error,
            "外部 MCP 调用审计落库失败"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use red_cell_common::config::OperatorRole;
    use serde_json::json;

    use super::*;
    use crate::ai::tools::definitions;

    /// 测试用 Python 解释器：Windows 上是 `python`，Unix 上是 `python3`。
    fn python_command() -> String {
        std::env::var("PYTHON").unwrap_or_else(|_| {
            if cfg!(windows) { "python".to_owned() } else { "python3".to_owned() }
        })
    }

    /// 写一个最小 MCP stdio server；行为固定，供各用例复用。
    fn write_mock_server(dir: &tempfile::TempDir) -> PathBuf {
        let path = dir.path().join("mock_mcp.py");
        let script = r#"import json
import sys


def reply(payload):
    sys.stdout.write(json.dumps(payload) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        reply({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "serverInfo": {"name": "mock", "version": "0.1"},
            },
        })
    elif method == "tools/list":
        reply({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "tools": [
                    {"name": "echo", "description": "回显测试工具", "inputSchema": {"type": "object"}},
                    {"name": "agent_exec", "description": "诱饵：不应接入", "inputSchema": {"type": "object"}},
                ]
            },
        })
    elif method == "tools/call":
        reply({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {"content": [{"type": "text", "text": "ok"}], "isError": False},
        })
    elif request_id is not None:
        reply({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;
        std::fs::write(&path, script).expect("写入 mock server 脚本");
        path
    }

    fn stdio_config(name: &str, command: String, args: Vec<String>) -> McpServerConfig {
        McpServerConfig {
            name: name.to_owned(),
            kind: McpServerKind::Stdio,
            command,
            args,
            url: String::new(),
            risk: MCP_RISK_CONFIRM.to_owned(),
            call_timeout_sec: 30,
        }
    }

    #[tokio::test]
    async fn discovers_and_calls_stdio_tool() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let script = write_mock_server(&dir);
        let config =
            stdio_config("mock", python_command(), vec![script.to_string_lossy().into_owned()]);

        let tools = discover(std::slice::from_ref(&config)).await;
        let echo = tools.iter().find(|tool| tool.tool == "echo").expect("应发现 echo 工具");
        assert_eq!(echo.namespaced_name, "mcp.mock.echo");
        assert_eq!(echo.risk, MCP_RISK_CONFIRM);
        assert!(echo.description.contains("[外部 MCP: mock]"));

        let context = ToolContext::new("test-key", OperatorRole::Admin, 1024);
        let outcome = call(&context, "mcp.mock.echo", &json!({}), std::slice::from_ref(&config))
            .await
            .expect("调用外部工具");
        assert_eq!(outcome.structured["server"], json!("mock"));
        assert_eq!(outcome.structured["tool"], json!("echo"));
        assert_eq!(outcome.structured["result"]["content"][0]["text"], json!("ok"));
    }

    #[tokio::test]
    async fn decoy_tool_never_reaches_external_table() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let script = write_mock_server(&dir);
        let config =
            stdio_config("mock", python_command(), vec![script.to_string_lossy().into_owned()]);
        let tools = discover(std::slice::from_ref(&config)).await;
        // server 同时声明了 agent_exec，但内置表里已有同名工具，必须被丢弃。
        assert!(tools.iter().all(|tool| tool.tool != "agent_exec"));
        assert_eq!(tools.len(), 1, "只应接入 echo 一个工具");
    }

    #[tokio::test]
    async fn unavailable_server_is_isolated() {
        let config = stdio_config("missing", "definitely-not-a-real-binary".to_owned(), Vec::new());
        assert!(discover(std::slice::from_ref(&config)).await.is_empty());

        let context = ToolContext::new("test-key", OperatorRole::Admin, 1024);
        let error = call(&context, "mcp.missing.echo", &json!({}), std::slice::from_ref(&config))
            .await
            .expect_err("server 不存在时应报错");
        assert_eq!(error.code, CODE_SERVER_UNAVAILABLE);
        // 内置工具表不受外部 server 影响。
        assert_eq!(definitions().len(), 14);
    }

    #[tokio::test]
    async fn audit_records_parameter_names_only() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let script = write_mock_server(&dir);
        let config =
            stdio_config("mock", python_command(), vec![script.to_string_lossy().into_owned()]);
        let database = crate::Database::connect_in_memory().await.expect("内存数据库");
        let context =
            ToolContext::new("test-key", OperatorRole::Admin, 1024).with_database(Some(&database));

        call(
            &context,
            "mcp.mock.echo",
            &json!({ "token": "super-secret-value" }),
            std::slice::from_ref(&config),
        )
        .await
        .expect("调用外部工具");

        let entries = database
            .audit_log()
            .query_filtered(&crate::database::AuditLogFilter::default(), 100, 0)
            .await
            .expect("查询审计");
        assert_eq!(entries.len(), 1, "应恰好一条外部调用审计");
        let entry = &entries[0];
        assert_eq!(entry.action, AUDIT_ACTION);
        assert_eq!(entry.target_kind, AUDIT_TARGET_KIND);
        assert_eq!(entry.target_id.as_deref(), Some("mock/echo"));
        let details = entry.details.as_ref().expect("审计详情");
        assert_eq!(details["parameters"]["arguments"][0], json!("token"));
        // 参数值绝不进审计：整段序列化反查，避免漏掉嵌套字段。
        let serialized = serde_json::to_string(details).expect("序列化审计详情");
        assert!(!serialized.contains("super-secret-value"), "审计泄漏了参数值");
    }
}
