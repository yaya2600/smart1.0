//! `agent_exec`：命令、脚本、截图。
//!
//! 从 teamserver 迁入单进程形态：命令不再拼成进程内 REST 请求，而是
//! 直接装进 [`CoreCommand`] 交给核心，省掉一层命令名解析与 JSON 往返。
//! 应答字段形状保持不变，上层调用方无需改动解析逻辑。

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use red_cell_common::demon::COMMAND_SCREENSHOT_ID;
use serde_json::{Value, json};
use tokio::time::Instant;

use smartlink_image::image_format::ImageFormat;

use super::super::types::{ToolError, ToolOutcome};
use super::runtime::{CoreCommand, CoreDispatch};
use super::{
    Args, DEFAULT_TASK_TIMEOUT_SECS, MAX_COMMAND_CHARS, MAX_TASK_TIMEOUT_SECS, POLL_INTERVAL_MS,
};

/// 抓屏模式的关键字：`command` 等于它时走 2510 任务。
const SCREENSHOT_KEYWORD: &str = "screenshot";

/// 执行一次 `agent_exec`。
pub async fn run(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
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
        return screenshot(core, &agent, timeout).await;
    }

    let shell = reader.optional_str("shell")?;
    let script = reader.optional_bool("script")?.unwrap_or(false);
    let command_line = build_command_line(core, &agent, command, shell, script).await?;

    let queued = core
        .dispatch(CoreCommand::AgentExec {
            agent_id: agent.clone(),
            command: command_line.clone(),
            command_id: None,
            wait: true,
            timeout_secs: timeout,
        })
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
    core: &dyn CoreDispatch,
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
        None => detect_shell(core, agent).await,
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
async fn detect_shell(core: &dyn CoreDispatch, agent: &str) -> String {
    let os = core
        .dispatch(CoreCommand::AgentShow { agent_id: agent.to_owned() })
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
    core: &dyn CoreDispatch,
    agent: &str,
    timeout: u64,
) -> Result<CapturedScreenshot, ToolError> {
    let queued = core
        .dispatch(CoreCommand::AgentExec {
            agent_id: agent.to_owned(),
            command: SCREENSHOT_KEYWORD.to_owned(),
            command_id: Some(COMMAND_SCREENSHOT_ID.to_owned()),
            wait: false,
            timeout_secs: timeout,
        })
        .await?;
    let task_id = queued
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::api("INVALID_TASK_RESPONSE", "任务响应缺少 task_id"))?
        .to_owned();

    let request_id = wait_for_request_id(core, agent, &task_id, timeout).await?;
    let loot = wait_for_screenshot_loot(core, agent, request_id, timeout).await?;
    let loot_id = loot
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ToolError::api("INVALID_LOOT_RESPONSE", "截图 loot 缺少 id"))?;
    let bytes = core.read_loot(loot_id).await?;
    let format = ImageFormat::sniff(&bytes);
    if format == ImageFormat::Unknown {
        return Err(ToolError::api("UNSUPPORTED_IMAGE", "截图字节既不是 PNG 也不是 BMP"));
    }

    Ok(CapturedScreenshot { task_id, request_id, loot_id, bytes, format })
}

/// `agent_exec` 的截图分支：原图直接内联返回，不做缩放与转码。
async fn screenshot(
    core: &dyn CoreDispatch,
    agent: &str,
    timeout: u64,
) -> Result<ToolOutcome, ToolError> {
    let captured = capture(core, agent, timeout).await?;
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
    core: &dyn CoreDispatch,
    agent: &str,
    task_id: &str,
    timeout: u64,
) -> Result<u32, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let status = core
            .dispatch(CoreCommand::AgentTaskStatus {
                agent_id: agent.to_owned(),
                task_id: task_id.to_owned(),
            })
            .await?;
        if let Some(raw) = status.get("request_id").and_then(Value::as_u64)
            && let Ok(value) = u32::try_from(raw)
        {
            return Ok(value);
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
    core: &dyn CoreDispatch,
    agent: &str,
    request_id: u32,
    timeout: u64,
) -> Result<Value, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let page = core
            .dispatch(CoreCommand::LootList {
                kind: "screenshot".to_owned(),
                agent_id: agent.to_owned(),
                limit: 50,
            })
            .await?;
        if let Some(items) = page.get("items").and_then(Value::as_array)
            && let Some(found) = items.iter().find(|item| {
                item.get("metadata").is_some_and(|meta| request_id_matches(meta, request_id))
            })
        {
            return Ok(found.clone());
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::runtime::DispatchFuture;
    use super::*;

    /// 脚本化核心替身：按预设顺序回放应答，并记录收到的每条命令。
    ///
    /// 用它验证三件事：普通命令不指定 command_id、抓屏固定 2510、
    /// 轮询顺序符合「派发 → 查 request_id → 查 loot → 取图」。
    struct ScriptedCore {
        /// 待回放的 `dispatch` 应答；用完了会 panic，说明工具多发了一条命令。
        replies: Mutex<VecDeque<Value>>,
        /// 按调用顺序记录收到的命令。
        seen: Mutex<Vec<CoreCommand>>,
        /// 截图字节。
        loot: Vec<u8>,
    }

    impl ScriptedCore {
        /// 按给定应答序列构造替身。
        fn new(replies: Vec<Value>, loot: Vec<u8>) -> Self {
            Self { replies: Mutex::new(replies.into()), seen: Mutex::new(Vec::new()), loot }
        }

        /// 取走已记录的命令。
        fn take_seen(&self) -> Vec<CoreCommand> {
            std::mem::take(&mut *self.seen.lock().expect("命令记录锁未中毒"))
        }
    }

    impl CoreDispatch for ScriptedCore {
        fn dispatch<'a>(
            &'a self,
            command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            self.seen.lock().expect("命令记录锁未中毒").push(command);
            let reply = self
                .replies
                .lock()
                .expect("应答队列锁未中毒")
                .pop_front()
                .expect("脚本未提供足够应答");
            Box::pin(async move { Ok(reply) })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            let loot = self.loot.clone();
            Box::pin(async move { Ok(loot) })
        }
    }

    /// 普通命令必须原样下发，不套解释器、不指定 command_id、同步等待。
    #[tokio::test]
    async fn plain_command_goes_out_verbatim() {
        let core = ScriptedCore::new(
            vec![json!({ "task_id": "t-1", "output": "root", "exit_code": 0 })],
            Vec::new(),
        );
        let outcome = run(&core, &json!({ "agent": "06CD91F6", "command": "whoami" }))
            .await
            .expect("执行成功");

        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::AgentExec {
                agent_id: "06CD91F6".to_owned(),
                command: "whoami".to_owned(),
                command_id: None,
                wait: true,
                timeout_secs: DEFAULT_TASK_TIMEOUT_SECS,
            }]
        );
        assert_eq!(outcome.structured["task_id"], "t-1");
        assert_eq!(outcome.structured["output"], "root");
        assert_eq!(outcome.structured["exit_code"], 0);
    }

    /// `screenshot` 关键字走 2510 任务，固定 wait=false，并按序取回原图。
    #[tokio::test]
    async fn screenshot_uses_2510_and_reads_loot_bytes() {
        let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let core = ScriptedCore::new(
            vec![
                json!({ "task_id": "t-shot" }),
                json!({ "request_id": 4660 }),
                json!({ "items": [{ "id": 7, "metadata": { "request_id": "1234" } }] }),
            ],
            png.clone(),
        );

        let outcome = run(&core, &json!({ "agent": "06CD91F6", "command": "SCREENSHOT" }))
            .await
            .expect("抓屏成功");

        let seen = core.take_seen();
        assert_eq!(seen.len(), 3, "应为派发 + 查 request_id + 查 loot 三条命令");
        assert_eq!(
            seen[0],
            CoreCommand::AgentExec {
                agent_id: "06CD91F6".to_owned(),
                command: SCREENSHOT_KEYWORD.to_owned(),
                command_id: Some(COMMAND_SCREENSHOT_ID.to_owned()),
                wait: false,
                timeout_secs: DEFAULT_TASK_TIMEOUT_SECS,
            }
        );
        assert_eq!(
            seen[1],
            CoreCommand::AgentTaskStatus {
                agent_id: "06CD91F6".to_owned(),
                task_id: "t-shot".to_owned(),
            }
        );
        assert_eq!(
            seen[2],
            CoreCommand::LootList {
                kind: "screenshot".to_owned(),
                agent_id: "06CD91F6".to_owned(),
                limit: 50,
            }
        );
        assert_eq!(outcome.structured["request_id"], "1234");
        assert_eq!(outcome.structured["loot_id"], 7);
        assert_eq!(outcome.structured["size_bytes"], 8);
    }

    /// 指定 shell 时按脚本包装；powershell 走 base64，sh 走单引号。
    #[tokio::test]
    async fn script_mode_wraps_with_requested_shell() {
        let core = ScriptedCore::new(
            vec![json!({ "task_id": "t-2", "output": "", "exit_code": 0 })],
            Vec::new(),
        );
        run(
            &core,
            &json!({ "agent": "06CD91F6", "command": "echo hi", "script": true, "shell": "cmd" }),
        )
        .await
        .expect("执行成功");

        let seen = core.take_seen();
        match &seen[0] {
            CoreCommand::AgentExec { command, .. } => assert_eq!(command, "cmd /C echo hi"),
            other => panic!("期望 AgentExec，实际 {other:?}"),
        }
    }

    /// 没指定 shell 时按 OSVersion 猜；Windows 用 powershell。
    #[tokio::test]
    async fn shell_detection_reads_os_version() {
        let core = ScriptedCore::new(
            vec![
                json!({ "OSVersion": "Windows 11 23H2" }),
                json!({ "task_id": "t-3", "output": "", "exit_code": 0 }),
            ],
            Vec::new(),
        );
        run(&core, &json!({ "agent": "06CD91F6", "command": "whoami", "script": true }))
            .await
            .expect("执行成功");

        let seen = core.take_seen();
        assert_eq!(seen[0], CoreCommand::AgentShow { agent_id: "06CD91F6".to_owned() });
        match &seen[1] {
            CoreCommand::AgentExec { command, .. } => {
                assert!(command.starts_with("powershell -NoProfile"), "实际 {command}")
            }
            other => panic!("期望 AgentExec，实际 {other:?}"),
        }
    }

    /// 超长命令必须在派发前被拦下，不浪费一次 agent 往返。
    #[tokio::test]
    async fn overlong_command_is_rejected_before_dispatch() {
        let core = ScriptedCore::new(Vec::new(), Vec::new());
        let long = "a".repeat(MAX_COMMAND_CHARS + 1);

        let error =
            run(&core, &json!({ "agent": "06CD91F6", "command": long })).await.expect_err("应拒绝");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty(), "不应派发任何命令");
    }

    /// loot 元数据的 request_id 支持十六进制字符串与数字两种形状。
    #[test]
    fn request_id_matches_both_shapes() {
        assert!(request_id_matches(&json!({ "request_id": "1A2B" }), 0x1A2B));
        assert!(request_id_matches(&json!({ "request_id": "0x1a2b" }), 0x1A2B));
        assert!(request_id_matches(&json!({ "request_id": 6699 }), 6699));
        assert!(!request_id_matches(&json!({ "request_id": "1A2C" }), 0x1A2B));
        assert!(!request_id_matches(&json!({}), 1));
    }
}
