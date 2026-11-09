//! `agent_exec`：命令、脚本、截图。

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use red_cell_common::demon::COMMAND_SCREENSHOT_ID;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::image_format::ImageFormat;

use super::super::session::SessionApi;
use super::super::types::{ToolError, ToolOutcome};
use super::{
    Args, DEFAULT_TASK_TIMEOUT_SECS, MAX_COMMAND_CHARS, MAX_TASK_TIMEOUT_SECS, POLL_INTERVAL_MS,
};

/// 抓屏模式的关键字：`command` 等于它时走 2510 任务。
const SCREENSHOT_KEYWORD: &str = "screenshot";

/// 执行一次 `agent_exec`。
pub async fn run(api: &SessionApi, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let agent = reader.agent_id()?;
    let command = reader.required_str("command")?;
    if command.chars().count() > MAX_COMMAND_CHARS {
        return Err(ToolError::invalid(format!("command 超过 {MAX_COMMAND_CHARS} 字符上限")));
    }
    let timeout = reader
        .optional_u64("timeout", 1, MAX_TASK_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TASK_TIMEOUT_SECS);

    if command.eq_ignore_ascii_case(SCREENSHOT_KEYWORD) {
        return screenshot(api, &agent, timeout).await;
    }

    let shell = reader.optional_str("shell")?;
    let script = reader.optional_bool("script")?.unwrap_or(false);
    let command_line = build_command_line(api, &agent, command, shell, script).await?;

    let queued = api
        .call(
            "agent.exec",
            &json!({
                "id": agent,
                "command": command_line,
                "wait": true,
                "timeout": timeout,
            }),
        )
        .await?;

    Ok(ToolOutcome::text(json!({
        "agent": agent,
        "command": command_line,
        "task_id": queued.get("task_id").cloned().unwrap_or(Value::Null),
        "output": queued.get("output").cloned().unwrap_or(Value::Null),
        "exit_code": queued.get("exit_code").cloned().unwrap_or(Value::Null),
    })))
}

/// 按目标系统与指定 shell 生成最终命令行。
async fn build_command_line(
    api: &SessionApi,
    agent: &str,
    command: &str,
    shell: Option<&str>,
    script: bool,
) -> Result<String, ToolError> {
    // 普通命令直接交给 Demon 的 proc_create，不再套解释器。
    if !script && shell.is_none() {
        return Ok(command.to_owned());
    }

    let shell = match shell {
        Some(value) => value.to_owned(),
        None => detect_shell(api, agent).await,
    };

    match shell.as_str() {
        "powershell" | "pwsh" => Ok(powershell_wrapped(command)),
        "cmd" => Ok(format!("cmd /C {command}")),
        "bash" | "sh" | "" => Ok(sh_wrapped(&shell, command)),
        other => Err(ToolError::invalid(format!(
            "不支持的 shell `{other}`，可选 sh / bash / powershell / cmd"
        ))),
    }
}

/// 没指定 shell 时按 agent 的系统版本猜一个。
async fn detect_shell(api: &SessionApi, agent: &str) -> String {
    let os = api
        .call("agent.show", &json!({ "id": agent }))
        .await
        .ok()
        .and_then(|data| {
            data.get("OSVersion")
                .or_else(|| data.get("os_version"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();

    if os.to_ascii_lowercase().contains("windows") {
        "powershell".to_owned()
    } else {
        "sh".to_owned()
    }
}

/// PowerShell 用 `-EncodedCommand`，避免引号、换行与 `$` 被宿主 shell 吃掉。
fn powershell_wrapped(script: &str) -> String {
    let mut utf16 = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    format!(
        "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
        BASE64.encode(utf16)
    )
}

/// POSIX shell 用单引号包裹，内部的单引号按 `'\''` 转义。
fn sh_wrapped(shell: &str, script: &str) -> String {
    let quoted = script.replace('\'', "'\\''");
    let interpreter = if shell == "bash" { "bash" } else { "sh" };
    format!("{interpreter} -c '{quoted}'")
}

/// 一次抓屏取回的原图。
///
/// `exec` 与 `screen_read` 共用同一段 2510 → loot 取图流程；这里把产物
/// 与定位信息一起返回，两个工具各自决定后续怎么编码、怎么上报。
pub(crate) struct CapturedScreenshot {
    /// 任务 ID，来自 `agent.exec` 的响应。
    pub(crate) task_id: String,
    /// 任务实际分配的请求 ID。
    pub(crate) request_id: u32,
    /// 截图在 loot 库里的主键。
    pub(crate) loot_id: i64,
    /// 原图字节（PNG 或 BMP）。
    pub(crate) bytes: Vec<u8>,
    /// 按魔数识别出的容器格式。
    pub(crate) format: ImageFormat,
}

/// 投递 2510 抓屏任务，等 request_id 与 loot，再取图片字节。
pub(crate) async fn capture(
    api: &SessionApi,
    agent: &str,
    timeout: u64,
) -> Result<CapturedScreenshot, ToolError> {
    let queued = api
        .call(
            "agent.exec",
            &json!({
                "id": agent,
                "command": SCREENSHOT_KEYWORD,
                "command_id": COMMAND_SCREENSHOT_ID,
                "wait": false,
            }),
        )
        .await?;
    let task_id = queued
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::api("INVALID_TASK_RESPONSE", "任务响应缺少 task_id"))?
        .to_owned();

    let request_id = wait_for_request_id(api, agent, &task_id, timeout).await?;
    let loot = wait_for_screenshot_loot(api, agent, request_id, timeout).await?;
    let loot_id = loot
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ToolError::api("INVALID_LOOT_RESPONSE", "截图 loot 缺少 id"))?;
    let bytes = api.loot_bytes(loot_id).await?;
    let format = ImageFormat::sniff(&bytes);
    if format == ImageFormat::Unknown {
        return Err(ToolError::api("UNSUPPORTED_IMAGE", "截图字节既不是 PNG 也不是 BMP"));
    }

    Ok(CapturedScreenshot { task_id, request_id, loot_id, bytes, format })
}

/// `agent_exec` 的截图分支：原图直接内联返回，不做缩放与转码。
async fn screenshot(api: &SessionApi, agent: &str, timeout: u64) -> Result<ToolOutcome, ToolError> {
    let captured = capture(api, agent, timeout).await?;
    let mime = captured.format.content_type().to_owned();
    let payload = json!({
        "agent": agent,
        "task_id": captured.task_id,
        "request_id": format!("{:X}", captured.request_id),
        "loot_id": captured.loot_id,
        "mime_type": mime,
        "size_bytes": captured.bytes.len(),
    });
    Ok(ToolOutcome::with_image(payload, mime, &captured.bytes))
}

/// 轮询任务状态直到 `request_id` 出现。
async fn wait_for_request_id(
    api: &SessionApi,
    agent: &str,
    task_id: &str,
    timeout: u64,
) -> Result<u32, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let status =
            api.call("agent.task_status", &json!({ "id": agent, "task_id": task_id })).await?;
        if let Some(raw) = status.get("request_id").and_then(Value::as_u64) {
            if let Ok(value) = u32::try_from(raw) {
                return Ok(value);
            }
        }
        if Instant::now() >= deadline {
            return Err(ToolError::timeout(format!(
                "等待任务 {task_id} 分配 request_id 超时（{timeout} 秒）"
            )));
        }
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// 轮询 loot，按 `metadata.request_id` 找这次截图的产物。
async fn wait_for_screenshot_loot(
    api: &SessionApi,
    agent: &str,
    request_id: u32,
    timeout: u64,
) -> Result<Value, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let page = api
            .call("loot.list", &json!({ "kind": "screenshot", "agent_id": agent, "limit": 50 }))
            .await?;
        if let Some(items) = page.get("items").and_then(Value::as_array) {
            if let Some(found) = items.iter().find(|item| {
                item.get("metadata").is_some_and(|meta| request_id_matches(meta, request_id))
            }) {
                return Ok(found.clone());
            }
        }
        if Instant::now() >= deadline {
            return Err(ToolError::timeout(format!(
                "等待截图 loot 超时（{timeout} 秒）；目标可能仍在传输"
            )));
        }
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// loot 元数据里的 `request_id` 可能是十六进制字符串或数字。
fn request_id_matches(metadata: &Value, request_id: u32) -> bool {
    match metadata.get("request_id") {
        Some(Value::String(text)) => {
            let digits = text
                .trim()
                .strip_prefix("0x")
                .or_else(|| text.trim().strip_prefix("0X"))
                .unwrap_or(text.trim());
            u32::from_str_radix(digits, 16).ok() == Some(request_id)
        }
        Some(Value::Number(number)) => number.as_u64() == Some(u64::from(request_id)),
        _ => false,
    }
}
