//! `workspace_write_file`：整文件写入，自动创建父目录。

use serde_json::{Value, json};
use tokio::fs;
use tracing::info;

use super::super::Args;
use super::{resolve_workspace_path, workspace_root};
use crate::ai::types::{ToolError, ToolOutcome};

/// 写入内容上限：4 MiB。
const MAX_WRITE_BYTES: usize = 4 * 1024 * 1024;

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
    let existed = fs::try_exists(&path).await.unwrap_or(false);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).await.map_err(|error| {
            ToolError::new("IO_ERROR", format!("创建目录 {} 失败：{error}", parent.display()))
        })?;
    }
    fs::write(&path, content.as_bytes()).await.map_err(|error| {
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
