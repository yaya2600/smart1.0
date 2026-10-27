//! `red-cell mcp-stdio`：把 stdio 上的 MCP 消息转发到 teamserver 的 `/mcp`。
//!
//! 给只支持 stdio 传输的客户端用（Claude Desktop、部分 IDE 插件）。每读一行
//! JSON 就发一次 `POST /mcp`；有 `id` 的请求把响应原样写回 stdout，无 `id` 的
//! 通知直接忽略回包。MCP 语义全部由 teamserver 处理，这里只做传输，避免两处
//! 实现漂移。

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::debug;

/// HTTP 请求超时：`run_task` 默认最多等 120 秒，这里留到 10 分钟。
const REQUEST_TIMEOUT_SECS: u64 = 600;

/// 连接超时：teamserver 通常在本地或内网，10 秒足够。
const CONNECT_TIMEOUT_SECS: u64 = 10;

/// 运行转发循环，直到 stdin 关闭。
///
/// # Errors
///
/// HTTP 客户端构造失败、stdin/stdout 读写失败时返回错误。
pub async fn run(url: String, token: Option<String>, insecure: bool) -> Result<()> {
    let token = token
        .or_else(|| std::env::var("RC_TOKEN").ok())
        .or_else(|| std::env::var("RC_API_KEY").ok())
        .filter(|value| !value.trim().is_empty());

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        // teamserver 默认使用自签证书；`--insecure` 明确表示接受这一现状。
        .danger_accept_invalid_certs(insecure)
        .build()
        .context("构造 HTTP 客户端失败")?;

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await.context("读取 stdin 失败")? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let message: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("JSON 解析失败：{error}") }
                });
                write_line(&mut stdout, &payload).await?;
                continue;
            }
        };

        let is_notification = message.get("id").is_none();
        let mut request =
            client.post(&url).header("content-type", "application/json").json(&message);
        if let Some(token) = token.as_deref() {
            request = request.header("x-api-key", token);
        }

        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                if is_notification {
                    continue;
                }
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": message.get("id").cloned().unwrap_or(Value::Null),
                    "error": { "code": -32000, "message": format!("转发到 {url} 失败：{error}") }
                });
                write_line(&mut stdout, &payload).await?;
                continue;
            }
        };

        // 通知按协议不能回包。
        if is_notification {
            continue;
        }

        let status = response.status();
        let body = response.text().await.context("读取 teamserver 响应失败")?;
        if !status.is_success() {
            debug!(%status, %body, "mcp-stdio 转发被拒绝");
            let payload = json!({
                "jsonrpc": "2.0",
                "id": message.get("id").cloned().unwrap_or(Value::Null),
                "error": {
                    "code": -32000,
                    "message": format!("teamserver 返回 HTTP {status}：{body}")
                }
            });
            write_line(&mut stdout, &payload).await?;
            continue;
        }

        let trimmed = body.trim();
        if trimmed.is_empty() {
            continue;
        }
        stdout.write_all(trimmed.as_bytes()).await.context("写 stdout 失败")?;
        stdout.write_all(b"\n").await.context("写 stdout 失败")?;
        stdout.flush().await.context("刷新 stdout 失败")?;
    }

    Ok(())
}

/// 把一条 JSON 写成单行并刷新。
async fn write_line(stdout: &mut tokio::io::Stdout, value: &Value) -> Result<()> {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned());
    stdout.write_all(text.as_bytes()).await.context("写 stdout 失败")?;
    stdout.write_all(b"\n").await.context("写 stdout 失败")?;
    stdout.flush().await.context("刷新 stdout 失败")?;
    Ok(())
}
