//! `workspace_read_file`：按行读取工作区文件，返回带行号的内容。

use serde_json::{Value, json};
use tokio::fs;

use super::super::Args;
use super::{resolve_workspace_path, workspace_root};
use crate::ai::types::{ToolError, ToolOutcome};

/// 读取文件上限：8 MiB，超过应改用 shell 的 head/sed 分段读取。
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
/// 默认读取行数。
const DEFAULT_READ_LINES: usize = 200;
/// 单次最多读取行数。
const MAX_READ_LINES: usize = 2000;
/// offset 允许的最大行号，防止数字溢出。
const MAX_READ_OFFSET: u64 = 1_000_000;

/// 按行读取工作区文件。
pub async fn run_read(args: &Value) -> Result<ToolOutcome, ToolError> {
    let args = Args::new(args);
    let raw = args.required_str("path")?;
    let path = resolve_workspace_path(raw, &workspace_root())?;
    let metadata = fs::metadata(&path)
        .await
        .map_err(|error| ToolError::not_found(format!("读取 {} 失败：{error}", path.display())))?;
    if metadata.len() > MAX_READ_BYTES {
        return Err(ToolError::invalid(format!(
            "文件 {} 字节，超过 {MAX_READ_BYTES} 上限；请用 workspace_shell 分段读取",
            metadata.len()
        )));
    }
    let bytes = fs::read(&path)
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
