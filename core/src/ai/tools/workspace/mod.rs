//! 本机工作区工具：让内置 AI 在本机读写代码、跑命令、编译调试。
//!
//! 四个工具分工：
//! - [`shell::run_shell`]：执行本机 shell 命令（编译、测试、git、调试）；
//! - [`read::run_read`]：按行读取文件并带行号；
//! - [`write::run_write`]：整文件写入，自动创建父目录；
//! - [`edit::run_edit`]：按旧串精确替换，避免整文件重写。
//!
//! 文件类工具被限制在工作区根目录内（环境变量 `RC_WORKSPACE_ROOT`，缺省为
//! 进程当前目录）；shell 可以切到任意已存在目录，与 GUI 本机操作等价，无确认闸门。
//!
//! 本模块只放四个子工具共用的路径解析、工作区根目录与输出截断；具体工具
//! 落在各自子模块，避免单文件继续膨胀。

use std::path::{Component, Path, PathBuf};

use crate::ai::types::ToolError;

/// `workspace_edit_file`：精确替换文件片段。
pub mod edit;
/// `workspace_read_file`：按行读取文件。
pub mod read;
/// `workspace_shell`：执行本机命令。
pub mod shell;
/// `workspace_write_file`：整文件写入。
pub mod write;

pub use edit::run_edit;
pub use read::run_read;
pub use shell::run_shell;
pub use write::run_write;

/// 环境变量：工作区根目录。
pub const WORKSPACE_ROOT_ENV: &str = "RC_WORKSPACE_ROOT";

/// 输出截断标记；保留头尾，避免把编译错误的最后几行裁掉。
pub(crate) const TRUNCATE_MARKER: &str = "\n...（输出过长，中间已省略）...\n";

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
pub(crate) fn resolve_workspace_path(raw: &str, root: &Path) -> Result<PathBuf, ToolError> {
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
pub(crate) fn resolve_existing_dir(raw: &str, root: &Path) -> Result<PathBuf, ToolError> {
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
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR_STR),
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

/// 按字节截断，并保证落在 UTF-8 字符边界上。
pub(crate) fn truncate_bytes(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let end = floor_char_boundary(text, max);
    (text[..end].to_owned(), true)
}

/// 保留头尾、截断中间；头占四分之一，尾保留更多，便于看编译错误末尾。
pub(crate) fn truncate_output(text: &str, max: usize) -> (String, bool) {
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

    /// 工作区内的相对路径解析成根目录下的绝对路径。
    #[test]
    fn resolve_keeps_paths_inside_root() {
        let root = normalize(Path::new("/opt/red-cell")).expect("根路径可规范化");
        let path = resolve_workspace_path("teamserver/src/main.rs", &root).expect("路径应被接受");
        assert_eq!(path, PathBuf::from("/opt/red-cell/teamserver/src/main.rs"));
    }

    /// 绝对路径逃逸与 `..` 上跳都必须被拒绝。
    #[test]
    fn resolve_rejects_parent_escape() {
        let root = normalize(Path::new("/opt/red-cell")).expect("根路径可规范化");
        assert!(resolve_workspace_path("../etc/passwd", &root).is_err());
        assert!(resolve_workspace_path("/etc/passwd", &root).is_err());
    }

    /// 截断必须落在字符边界，不能切开多字节字符。
    #[test]
    fn truncate_respects_char_boundary() {
        let (text, truncated) = truncate_output("中文abc", 4);
        assert!(truncated);
        assert_eq!(text, "中");
    }

    /// 超长输出保留头尾，中间用标记替换。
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
