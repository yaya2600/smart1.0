//! `workspace_edit_file`：按旧串精确替换文件内容，避免整文件重写。

use serde_json::{Value, json};
use tokio::fs;
use tracing::info;

use super::super::Args;
use super::{resolve_workspace_path, workspace_root};
use crate::ai::types::{ToolError, ToolOutcome};

/// 编辑时允许读入的文件上限。
const MAX_EDIT_BYTES: u64 = 8 * 1024 * 1024;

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
    let metadata = fs::metadata(&path)
        .await
        .map_err(|error| ToolError::not_found(format!("读取 {} 失败：{error}", path.display())))?;
    if metadata.len() > MAX_EDIT_BYTES {
        return Err(ToolError::invalid(format!(
            "文件 {} 字节，超过 {MAX_EDIT_BYTES} 上限",
            metadata.len()
        )));
    }
    let text = fs::read_to_string(&path)
        .await
        .map_err(|error| ToolError::not_found(format!("读取 {} 失败：{error}", path.display())))?;

    let (updated, replaced) = apply_edit(&text, old, new, replace_all)?;
    fs::write(&path, updated.as_bytes()).await.map_err(|error| {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 多处命中时必须显式 `replace_all=true`，否则拒绝执行。
    #[test]
    fn edit_requires_unique_match() {
        let text = "let a = 1;\nlet a = 1;\n";
        assert!(apply_edit(text, "let a = 1;", "let a = 2;", false).is_err());
        let (updated, replaced) =
            apply_edit(text, "let a = 1;", "let a = 2;", true).expect("全量替换");
        assert_eq!(replaced, 2);
        assert_eq!(updated.matches("let a = 2;").count(), 2);
    }

    /// 锚点不存在时给出可操作的错误，而不是静默写入。
    #[test]
    fn edit_reports_missing_anchor() {
        assert!(apply_edit("hello", "world", "x", false).is_err());
    }
}
