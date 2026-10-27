//! 本机工作区工具：让内置 AI 在 teamserver 所在机器上读写代码、跑命令、编译调试。
//!
//! 四个工具分工：
//! - [`TOOL_WORKSPACE_SHELL`]：执行本机 shell 命令（编译、测试、git、调试）；
//! - [`TOOL_WORKSPACE_READ`]：按行读取文件并带行号；
//! - [`TOOL_WORKSPACE_WRITE`]：整文件写入，自动创建父目录；
//! - [`TOOL_WORKSPACE_EDIT`]：按旧串精确替换，避免整文件重写。
//!
//! 文件类工具被限制在工作区根目录内（环境变量 `RC_WORKSPACE_ROOT`，缺省为
//! 进程当前目录）；shell 可以切到任意已存在目录，破坏性命令仍走人工确认。

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::process::Command;
use tracing::info;

use super::Args;
use crate::ai::types::{ToolError, ToolOutcome};

/// 工具名：本机 shell 命令。
pub const TOOL_WORKSPACE_SHELL: &str = "workspace_shell";
/// 工具名：读取文件。
pub const TOOL_WORKSPACE_READ: &str = "workspace_read_file";
/// 工具名：写入文件。
pub const TOOL_WORKSPACE_WRITE: &str = "workspace_write_file";
/// 工具名：精确替换文件内容。
pub const TOOL_WORKSPACE_EDIT: &str = "workspace_edit_file";

/// 环境变量：工作区根目录。
pub const WORKSPACE_ROOT_ENV: &str = "RC_WORKSPACE_ROOT";

/// 单条命令最大字符数：16 KiB，够放整段脚本。
const MAX_SHELL_CHARS: usize = 16 * 1024;
/// shell 默认超时秒数。
const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 120;
/// shell 超时上限秒数：15 分钟，够一次全量 release 编译。
const MAX_SHELL_TIMEOUT_SECS: u64 = 900;
/// stdout / stderr 各自保留的最大字节数：32 KiB。
const MAX_OUTPUT_BYTES: usize = 32 * 1024;
/// 读取文件上限：8 MiB，超过应改用 shell 的 head/sed 分段读取。
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
/// 默认读取行数。
const DEFAULT_READ_LINES: usize = 200;
/// 单次最多读取行数。
const MAX_READ_LINES: usize = 2000;
/// offset 允许的最大行号，防止数字溢出。
const MAX_READ_OFFSET: u64 = 1_000_000;
/// 写入内容上限：4 MiB。
const MAX_WRITE_BYTES: usize = 4 * 1024 * 1024;
/// 编辑时允许读入的文件上限。
const MAX_EDIT_BYTES: u64 = 8 * 1024 * 1024;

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
    let root = workspace_root();
    let cwd = match args.optional_str("cwd")? {
        Some(raw) => resolve_existing_dir(raw, &root)?,
        None => root,
    };

    let started = Instant::now();
    let mut child = Command::new("sh");
    child
        .arg("-c")
        .arg(command)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(Duration::from_secs(timeout_sec), child.output()).await
    {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Err(ToolError::new("IO_ERROR", format!("启动命令失败：{error}")));
        }
        Err(_) => {
            info!(%command, cwd = %cwd.display(), timeout_sec, "本机命令超时");
            return Err(ToolError::new(
                "TIMEOUT",
                format!("命令超过 {timeout_sec} 秒未结束，已终止"),
            ));
        }
    };

    let (stdout, stdout_truncated) =
        truncate_output(&String::from_utf8_lossy(&output.stdout), MAX_OUTPUT_BYTES);
    let (stderr, stderr_truncated) =
        truncate_output(&String::from_utf8_lossy(&output.stderr), MAX_OUTPUT_BYTES);
    let exit_code = output.status.code().unwrap_or(-1);
    let duration_ms = started.elapsed().as_millis() as u64;

    info!(
        %command,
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

/// 按行读取工作区文件。
pub async fn run_read(args: &Value) -> Result<ToolOutcome, ToolError> {
    let args = Args::new(args);
    let raw = args.required_str("path")?;
    let path = resolve_workspace_path(raw, &workspace_root())?;
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|error| ToolError::not_found(format!("读取 {} 失败：{error}", path.display())))?;
    if metadata.len() > MAX_READ_BYTES {
        return Err(ToolError::invalid(format!(
            "文件 {} 字节，超过 {MAX_READ_BYTES} 上限；请用 workspace_shell 分段读取",
            metadata.len()
        )));
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|error| ToolError::not_found(format!("读取 {} 失败：{error}", path.display())))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| ToolError::invalid("文件不是 UTF-8 文本，无法按行读取"))?;

    let offset = args.optional_u64("offset", 0, MAX_READ_OFFSET)?.unwrap_or(0) as usize;
    let limit = args
        .optional_u64("limit", 1, MAX_READ_LINES as u64)?
        .unwrap_or(DEFAULT_READ_LINES as u64) as usize;

    let all_lines: Vec<&str> = text.lines().collect();
    let total = all_lines.len();
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let mut numbered = String::new();
    for (index, line) in all_lines[start..end].iter().enumerate() {
        numbered.push_str(&format!("{:>6}\t{line}\n", start + index + 1));
    }

    Ok(ToolOutcome::text(json!({
        "path": path.display().to_string(),
        "total_lines": total,
        "offset": start,
        "returned_lines": end - start,
        "content": numbered,
    })))
}

/// 整文件写入，自动创建父目录。
pub async fn run_write(args: &Value) -> Result<ToolOutcome, ToolError> {
    let args = Args::new(args);
    let raw = args.required_str("path")?;
    let content = args.required_raw_str("content")?;
    if content.len() > MAX_WRITE_BYTES {
        return Err(ToolError::invalid(format!(
            "写入内容 {} 字节，超过 {MAX_WRITE_BYTES} 上限",
            content.len()
        )));
    }
    let path = resolve_workspace_path(raw, &workspace_root())?;
    let existed = tokio::fs::try_exists(&path).await.unwrap_or(false);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|error| {
            ToolError::new("IO_ERROR", format!("创建目录 {} 失败：{error}", parent.display()))
        })?;
    }
    tokio::fs::write(&path, content.as_bytes()).await.map_err(|error| {
        ToolError::new("IO_ERROR", format!("写入 {} 失败：{error}", path.display()))
    })?;
    info!(path = %path.display(), bytes = content.len(), existed, "工作区文件写入");

    Ok(ToolOutcome::text(json!({
        "path": path.display().to_string(),
        "bytes": content.len(),
        "created": !existed,
        "updated": existed,
    })))
}

/// 按旧串精确替换文件内容。
pub async fn run_edit(args: &Value) -> Result<ToolOutcome, ToolError> {
    let args = Args::new(args);
    let raw = args.required_str("path")?;
    let old = args.required_raw_str("old")?;
    let new = args.required_raw_str("new")?;
    if old.is_empty() {
        return Err(ToolError::invalid("`old` 不能为空"));
    }
    let replace_all = args.optional_bool("replace_all")?.unwrap_or(false);
    let path = resolve_workspace_path(raw, &workspace_root())?;
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|error| ToolError::not_found(format!("读取 {} 失败：{error}", path.display())))?;
    if metadata.len() > MAX_EDIT_BYTES {
        return Err(ToolError::invalid(format!(
            "文件 {} 字节，超过 {MAX_EDIT_BYTES} 上限",
            metadata.len()
        )));
    }
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|error| ToolError::not_found(format!("读取 {} 失败：{error}", path.display())))?;

    let (updated, replaced) = apply_edit(&text, old, new, replace_all)?;
    tokio::fs::write(&path, updated.as_bytes()).await.map_err(|error| {
        ToolError::new("IO_ERROR", format!("写入 {} 失败：{error}", path.display()))
    })?;
    info!(path = %path.display(), replaced, "工作区文件编辑完成");

    Ok(ToolOutcome::text(json!({
        "path": path.display().to_string(),
        "replaced": replaced,
        "bytes": updated.len(),
    })))
}

/// 纯函数：执行替换并返回替换次数。
fn apply_edit(
    text: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<(String, usize), ToolError> {
    let matches = text.matches(old).count();
    if matches == 0 {
        return Err(ToolError::invalid("文件里找不到 `old` 指定的内容，请先读取确认原文"));
    }
    if matches > 1 && !replace_all {
        return Err(ToolError::invalid(format!(
            "`old` 匹配到 {matches} 处，请提供更长的上下文，或设置 replace_all=true"
        )));
    }
    let updated = if replace_all { text.replace(old, new) } else { text.replacen(old, new, 1) };
    Ok((updated, if replace_all { matches } else { 1 }))
}

/// 工作区根目录：优先环境变量，其次进程当前目录。
pub(crate) fn workspace_root() -> PathBuf {
    if let Some(raw) = std::env::var_os(WORKSPACE_ROOT_ENV) {
        let path = PathBuf::from(raw);
        if let Some(normalized) = normalize(&path) {
            return normalized;
        }
    }
    match std::env::current_dir() {
        Ok(path) => normalize(&path).unwrap_or(path),
        Err(_) => PathBuf::from("/"),
    }
}

/// 解析写入/读取路径，并强制留在工作区内。
fn resolve_workspace_path(raw: &str, root: &Path) -> Result<PathBuf, ToolError> {
    let candidate = Path::new(raw);
    let joined =
        if candidate.is_absolute() { candidate.to_path_buf() } else { root.join(candidate) };
    let normalized =
        normalize(&joined).ok_or_else(|| ToolError::invalid(format!("路径越界：{raw}")))?;
    if !normalized.starts_with(root) {
        return Err(ToolError::invalid(format!("路径必须在工作区 {} 内：{raw}", root.display())));
    }
    Ok(normalized)
}

/// 解析 shell 的 cwd：允许绝对路径，但目录必须存在。
fn resolve_existing_dir(raw: &str, root: &Path) -> Result<PathBuf, ToolError> {
    let candidate = Path::new(raw);
    let joined =
        if candidate.is_absolute() { candidate.to_path_buf() } else { root.join(candidate) };
    let normalized =
        normalize(&joined).ok_or_else(|| ToolError::invalid(format!("cwd 路径越界：{raw}")))?;
    if !normalized.is_dir() {
        return Err(ToolError::not_found(format!("cwd 不存在或不是目录：{raw}")));
    }
    Ok(normalized)
}

/// 规范化路径：消掉 `.` 与 `..`，解析到根仍继续上跳时返回 None。
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Some(out)
}

/// 输出截断标记；保留头尾，避免把编译错误的最后几行裁掉。
const TRUNCATE_MARKER: &str = "\n...（输出过长，中间已省略）...\n";

/// 按字节截断，并保证落在 UTF-8 字符边界上。
fn truncate_bytes(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let end = floor_char_boundary(text, max);
    (text[..end].to_owned(), true)
}

/// 保留头尾、截断中间；头占四分之一，尾保留更多，便于看编译错误末尾。
fn truncate_output(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let marker_len = TRUNCATE_MARKER.len();
    if max <= marker_len + 2 {
        return truncate_bytes(text, max);
    }
    let head_budget = (max - marker_len) / 4;
    let tail_budget = max - marker_len - head_budget;
    let head_end = floor_char_boundary(text, head_budget);
    let tail_start = ceil_char_boundary(text, text.len() - tail_budget);
    let mut out = String::with_capacity(max);
    out.push_str(&text[..head_end]);
    out.push_str(TRUNCATE_MARKER);
    out.push_str(&text[tail_start..]);
    (out, true)
}

/// 向下取最近的 UTF-8 字符边界。
fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 向上取最近的 UTF-8 字符边界。
fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_keeps_paths_inside_root() {
        let root = normalize(Path::new("/opt/red-cell")).expect("根路径可规范化");
        let path = resolve_workspace_path("teamserver/src/main.rs", &root).expect("路径应被接受");
        assert_eq!(path, PathBuf::from("/opt/red-cell/teamserver/src/main.rs"));
    }

    #[test]
    fn resolve_rejects_parent_escape() {
        let root = normalize(Path::new("/opt/red-cell")).expect("根路径可规范化");
        assert!(resolve_workspace_path("../etc/passwd", &root).is_err());
        assert!(resolve_workspace_path("/etc/passwd", &root).is_err());
    }

    #[test]
    fn edit_requires_unique_match() {
        let text = "let a = 1;\nlet a = 1;\n";
        assert!(apply_edit(text, "let a = 1;", "let a = 2;", false).is_err());
        let (updated, replaced) =
            apply_edit(text, "let a = 1;", "let a = 2;", true).expect("全量替换");
        assert_eq!(replaced, 2);
        assert_eq!(updated.matches("let a = 2;").count(), 2);
    }

    #[test]
    fn edit_reports_missing_anchor() {
        assert!(apply_edit("hello", "world", "x", false).is_err());
    }

    #[test]
    fn truncate_respects_char_boundary() {
        let (text, truncated) = truncate_output("中文abc", 4);
        assert!(truncated);
        assert_eq!(text, "中");
    }

    #[test]
    fn truncate_keeps_head_and_tail() {
        let input = format!("HEAD{}TAIL", "x".repeat(200));
        let (text, truncated) = truncate_output(&input, 64);
        assert!(truncated);
        assert!(text.starts_with("HEAD"));
        assert!(text.ends_with("TAIL"));
        assert!(text.len() <= 64);
    }
}
