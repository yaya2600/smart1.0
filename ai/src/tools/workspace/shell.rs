//! `workspace_shell`：在本机执行一段命令。
//!
//! 平台差异：Windows 用 PowerShell（`powershell.exe`），其余系统用 `sh -c`。
//! 命令原文回给模型；落盘日志只保留掩码后的前 200 字符和完整命令摘要，
//! 避免口令、令牌被写进日志。

use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tracing::info;

use super::super::Args;
use super::{resolve_existing_dir, truncate_output, workspace_root};
use crate::types::{ToolError, ToolOutcome};

/// 单条命令最大字符数：16 KiB，够放整段脚本。
const MAX_SHELL_CHARS: usize = 16 * 1024;
/// shell 默认超时秒数。
const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 120;
/// shell 超时上限秒数：15 分钟，够一次全量 release 编译。
const MAX_SHELL_TIMEOUT_SECS: u64 = 900;
/// stdout / stderr 各自保留的最大字节数：32 KiB。
const MAX_OUTPUT_BYTES: usize = 32 * 1024;
/// 日志里保留的命令字符数；超出的部分不落盘，只留完整命令的摘要。
const LOGGED_COMMAND_MAX_CHARS: usize = 200;
/// 敏感参数关键字；命中后把参数值替换成掩码，避免口令和令牌进入日志。
const SENSITIVE_ARG_MARKERS: &[&str] =
    &["password", "passwd", "token", "secret", "key", "authorization"];
/// 敏感参数值的掩码占位符。
const REDACTED_VALUE: &str = "***";

/// 执行一次本机命令。
pub async fn run_shell(args: &Value) -> Result<ToolOutcome, ToolError> {
    let args = Args::new(args);
    let command = args.required_str("command")?;
    if command.chars().count() > MAX_SHELL_CHARS {
        return Err(ToolError::invalid(format!("命令超过 {MAX_SHELL_CHARS} 字符上限")));
    }
    let timeout_sec = args
        .optional_u64("timeout_sec", 1, MAX_SHELL_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_SHELL_TIMEOUT_SECS);
    // 日志只写掩码后的前 200 字符 + 完整命令摘要；原文仍回给模型。
    let command_preview = command_log_preview(command);
    let command_hash = command_digest(command);
    let root = workspace_root();
    let cwd = match args.optional_str("cwd")? {
        Some(raw) => resolve_existing_dir(raw, &root)?,
        None => root,
    };

    let started = Instant::now();
    let mut child = platform_command(command);
    child
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = child
        .spawn()
        .map_err(|error| ToolError::new("IO_ERROR", format!("启动命令失败：{error}")))?;
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| ToolError::new("IO_ERROR", "无法取得子进程 stdout 管道"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| ToolError::new("IO_ERROR", "无法取得子进程 stderr 管道"))?;
    // 两个流并发读取并持续排空：只保留前 MAX_OUTPUT_BYTES 字节，超出部分丢弃，
    // 避免 `child.output()` 把整段输出缓存在内存里被大输出命令打爆。
    // 超时必须同时覆盖子进程退出与管道 EOF：后台子进程可能继承 stdout/stderr，
    // 若只包住 `child.wait()`，随后等待管道读取会无限挂起。
    let collect = async {
        let (status, stdout, stderr) = tokio::join!(
            child.wait(),
            read_bounded(stdout_pipe, MAX_OUTPUT_BYTES),
            read_bounded(stderr_pipe, MAX_OUTPUT_BYTES),
        );
        (status, stdout, stderr)
    };
    let (status, (stdout_bytes, stdout_overflow), (stderr_bytes, stderr_overflow)) =
        match tokio::time::timeout(Duration::from_secs(timeout_sec), collect).await {
            Ok(values) => values,
            Err(_) => {
                // collect 被超时分支释放后 child 随 kill_on_drop 回收，不再等待管道 EOF。
                info!(command = %command_preview, command_hash = %command_hash, cwd = %cwd.display(), timeout_sec, "本机命令超时");
                return Err(ToolError::new(
                    "TIMEOUT",
                    format!("命令超过 {timeout_sec} 秒未结束，已终止"),
                ));
            }
        };
    let status =
        status.map_err(|error| ToolError::new("IO_ERROR", format!("等待命令结束失败：{error}")))?;

    let (stdout, stdout_text_truncated) =
        truncate_output(&String::from_utf8_lossy(&stdout_bytes), MAX_OUTPUT_BYTES);
    let (stderr, stderr_text_truncated) =
        truncate_output(&String::from_utf8_lossy(&stderr_bytes), MAX_OUTPUT_BYTES);
    let exit_code = status.code().unwrap_or(-1);
    let duration_ms = started.elapsed().as_millis() as u64;
    let stdout_truncated = stdout_text_truncated || stdout_overflow;
    let stderr_truncated = stderr_text_truncated || stderr_overflow;

    info!(
        command = %command_preview,
        command_hash = %command_hash,
        cwd = %cwd.display(),
        exit_code,
        duration_ms,
        "本机命令执行完成"
    );

    Ok(ToolOutcome::text(json!({
        "command": command,
        "cwd": cwd.display().to_string(),
        "exit_code": exit_code,
        "duration_ms": duration_ms,
        "stdout": stdout,
        "stderr": stderr,
        "truncated": stdout_truncated || stderr_truncated,
    })))
}

/// 有上限地读取一条子进程输出管道：最多保留 `max_bytes` 字节，其余内容继续读走丢弃。
async fn read_bounded<R: AsyncRead + Unpin>(mut reader: R, max_bytes: usize) -> (Vec<u8>, bool) {
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                if captured.len() < max_bytes {
                    let take = (max_bytes - captured.len()).min(read);
                    captured.extend_from_slice(&buffer[..take]);
                    if take < read {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (captured, truncated)
}

/// 按平台构造命令解释器。
///
/// Windows 必须用 PowerShell：仓库脚本、构建检查都按 PowerShell 语法书写。
/// `-NoProfile` 避免用户配置改变输出，`-NonInteractive` 防止命令卡在提示符。
fn platform_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut child = Command::new("powershell.exe");
        child.arg("-NoProfile").arg("-NonInteractive").arg("-Command").arg(command);
        child
    }
    #[cfg(not(windows))]
    {
        let mut child = Command::new("sh");
        child.arg("-c").arg(command);
        child
    }
}

/// 生成可落盘的命令预览：先掩码敏感参数值，再截到 200 字符。
fn command_log_preview(command: &str) -> String {
    let redacted = redact_command(command);
    let mut chars = redacted.chars();
    let mut preview: String = chars.by_ref().take(LOGGED_COMMAND_MAX_CHARS).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

/// 完整命令的 SHA-256；日志只保留摘要，便于关联同一条命令的多次记录。
fn command_digest(command: &str) -> String {
    hex::encode(Sha256::digest(command.as_bytes()))
}

/// 按 shell 引号规则切分命令，保证带空格的引号参数仍被视为一个 token。
fn split_shell_tokens(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let start = index;
        let mut quote: Option<u8> = None;
        while index < bytes.len() {
            let byte = bytes[index];
            if let Some(active) = quote {
                if byte == b'\\' && index + 1 < bytes.len() {
                    index += 2;
                    continue;
                }
                if byte == active {
                    quote = None;
                }
                index += 1;
            } else if byte == b'\'' || byte == b'"' {
                quote = Some(byte);
                index += 1;
            } else if byte.is_ascii_whitespace() {
                break;
            } else {
                index += 1;
            }
        }
        tokens.push(&input[start..index]);
    }
    tokens
}

/// 找到 token 中第一个独立出现的敏感关键字；`keyboard`、`monkey` 之类不算。
fn sensitive_marker(token: &str) -> Option<(usize, usize)> {
    let lower = token.to_ascii_lowercase();
    let mut best: Option<(usize, usize)> = None;
    for marker in SENSITIVE_ARG_MARKERS {
        let mut from = 0;
        while let Some(relative) = lower[from..].find(marker) {
            let start = from + relative;
            let end = start + marker.len();
            let before_ok = start == 0 || !lower.as_bytes()[start - 1].is_ascii_alphanumeric();
            let after_ok = end == lower.len() || !lower.as_bytes()[end].is_ascii_alphanumeric();
            if before_ok && after_ok {
                let replace = match best {
                    None => true,
                    Some((current, _)) => start < current,
                };
                if replace {
                    best = Some((start, end));
                }
                break;
            }
            from = end;
        }
    }
    best
}

/// 掩码单个 token；没有内联值时置位 `mask_next`，让调用方掩码下一个 token。
fn redact_token(token: &str, mask_next: &mut bool) -> String {
    let Some((start, end)) = sensitive_marker(token) else {
        return token.to_owned();
    };
    // `foo=password` 里的 password 是值而不是键，整段替换更安全。
    if token[..start].contains('=') || token[..start].contains(':') {
        return REDACTED_VALUE.to_owned();
    }
    let separator = token[end..]
        .char_indices()
        .find(|(_, ch)| *ch == '=' || *ch == ':')
        .map(|(offset, _)| end + offset);
    if let Some(separator) = separator {
        let mut redacted = String::with_capacity(token.len());
        redacted.push_str(&token[..=separator]);
        redacted.push_str(REDACTED_VALUE);
        // 保留成对的引号，避免日志里出现半截引号结构。
        redacted.push_str(trailing_quote_suffix(token));
        return redacted;
    }
    // `--password hunter2` 这类写法：保留键名，下一个 token 整体掩码。
    *mask_next = true;
    token.to_owned()
}

/// 返回 token 末尾连续的单双引号；掩码值后需要原样补回。
fn trailing_quote_suffix(token: &str) -> &str {
    let trimmed = token.trim_end_matches(['"', '\'']);
    &token[trimmed.len()..]
}

/// 对整条命令做敏感参数值掩码，并保留 token 之间的单个空格。
fn redact_command(command: &str) -> String {
    let mut output = String::with_capacity(command.len());
    let mut mask_next = false;
    for (index, token) in split_shell_tokens(command).iter().enumerate() {
        if index > 0 {
            output.push(' ');
        }
        if mask_next {
            output.push_str(REDACTED_VALUE);
            mask_next = false;
            continue;
        }
        output.push_str(&redact_token(token, &mut mask_next));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `KEY=value`、`--password=value` 与请求头里的令牌都要被掩码。
    #[test]
    fn redacts_inline_secret_values() {
        assert_eq!(redact_command("export API_TOKEN=abc123"), "export API_TOKEN=***");
        assert_eq!(
            redact_command("tool --password=hunter2 --verbose"),
            "tool --password=*** --verbose"
        );
        assert_eq!(
            redact_command("curl -H \"Authorization: Bearer abc.def\""),
            "curl -H \"Authorization:***\""
        );
    }

    /// 值与键分开写时，掩码落在下一个 token 上。
    #[test]
    fn redacts_value_after_separate_flag() {
        assert_eq!(
            redact_command("tool --password hunter2 --verbose"),
            "tool --password *** --verbose"
        );
        assert_eq!(redact_command("cmd secret abc"), "cmd secret ***");
    }

    /// 不含敏感关键字的命令保持原样。
    #[test]
    fn leaves_non_sensitive_words_alone() {
        let command = "cargo build --target x86_64-unknown-linux-musl";
        assert_eq!(redact_command(command), command);
    }

    /// 预览有长度上限；摘要固定 64 位十六进制且同命令稳定。
    #[test]
    fn preview_is_bounded_and_hash_is_stable() {
        let command = format!("echo {}", "a".repeat(300));
        let preview = command_log_preview(&command);
        assert!(preview.chars().count() <= LOGGED_COMMAND_MAX_CHARS + 1);
        let first = command_digest(&command);
        assert_eq!(first.len(), 64);
        assert_eq!(first, command_digest(&command));
        assert_ne!(first, command_digest("echo changed"));
    }
}
