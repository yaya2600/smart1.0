//! 工作区路径校验：把“用户/模型给的相对路径”钉死在指定根目录内。
//!
//! 借鉴 claw-code 的 `claw-analog/src/lib.rs` 中 `validate_rel_path` 与
//! `assert_workspace_path`（L1616 / L1640）：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 为什么两层校验都要有：
//! - 语法层（[`validate_relative_path`]）只做字符串/组件判断，
//!   能挡掉 `..`、绝对路径、反斜杠这些“一眼就不对”的输入；
//! - 真实层（[`assert_within_workspace`]）要处理目录穿越的真正来源——
//!   **符号链接**。拼出来的路径语法上没问题，但中间某层是指向工作区外的软链，
//!   所以必须对“已存在的最近祖先”做 canonicalize，再判断是否仍在根目录下。
//!
//! 这里刻意采用 fail-closed：
//! - 任何 `ParentDir` 直接拒绝（哪怕它最终回到工作区内），
//!   因为“允许 .. 再算是否越界”很容易在符号链接上算错；
//! - 根目录本身无法 canonicalize 时直接报错，而不是退化成字符串前缀比较。

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// 相对路径最大字符数：足够覆盖深层目录，又不至于被超长串打爆日志。
pub const MAX_RELATIVE_PATH_CHARS: usize = 4_096;
/// 路径语法错误码。
const CODE_INVALID: &str = "PATH_INVALID";
/// 路径逃逸错误码。
const CODE_ESCAPE: &str = "PATH_ESCAPE";
/// 无法解析工作区根目录时的错误码。
const CODE_WORKSPACE_UNAVAILABLE: &str = "WORKSPACE_UNAVAILABLE";
/// 工作区根目录环境变量；未设置时回退到 MCP 进程当前目录。
pub const ENV_WORKSPACE_ROOT: &str = "RC_AI_WORKSPACE";

/// 路径校验失败原因。
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum PathViolation {
    /// 空路径或全是空白。
    #[error("路径不能为空")]
    Empty,
    /// 超过长度上限。
    #[error("路径长度超过上限（{limit} 字符）")]
    TooLong {
        /// 上限值。
        limit: usize,
    },
    /// 含 NUL 字节，底层文件 API 会直接截断或报错。
    #[error("路径不能包含 NUL 字节")]
    NulByte,
    /// 含反斜杠：在 Windows 上等价于分隔符，容易被用来绕过“单段文件名”校验。
    #[error("路径不能包含反斜杠，请使用 /")]
    Backslash,
    /// 绝对路径。
    #[error("只接受相对路径，收到绝对路径")]
    Absolute,
    /// 含 `..` 段。
    #[error("路径不能包含 .. 段")]
    ParentSegment,
    /// 含根目录或 Windows 盘符前缀。
    #[error("路径不能包含根目录或盘符前缀")]
    RootOrPrefix,
    /// 解析后的真实路径落在工作区之外。
    #[error("路径解析后越出工作区：{path}")]
    EscapesWorkspace {
        /// 展示用的路径文本。
        path: String,
    },
    /// 工作区根目录不存在或不可读。
    #[error("工作区根目录不可用")]
    WorkspaceUnavailable,
}

impl PathViolation {
    /// 稳定错误码，供 CLI / MCP 映射。
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Empty
            | Self::TooLong { .. }
            | Self::NulByte
            | Self::Backslash
            | Self::Absolute
            | Self::ParentSegment
            | Self::RootOrPrefix => CODE_INVALID,
            Self::EscapesWorkspace { .. } => CODE_ESCAPE,
            Self::WorkspaceUnavailable => CODE_WORKSPACE_UNAVAILABLE,
        }
    }
}

/// 语法层校验：只允许 `Normal` 与 `CurDir` 组件。
///
/// 返回规范化后的相对路径（去掉 `./` 前缀）。
pub fn validate_relative_path(raw: &str) -> Result<PathBuf, PathViolation> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PathViolation::Empty);
    }
    if trimmed.chars().count() > MAX_RELATIVE_PATH_CHARS {
        return Err(PathViolation::TooLong { limit: MAX_RELATIVE_PATH_CHARS });
    }
    if trimmed.contains('\0') {
        return Err(PathViolation::NulByte);
    }
    // 反斜杠必须在解析组件之前拒绝：Windows 上 `Path` 会把 `a\..\b` 当成三段，
    // 但 POSIX 上它是**一个**文件名，两种解释的差异正是绕过点。
    if trimmed.contains('\\') {
        return Err(PathViolation::Backslash);
    }

    let mut normalized = PathBuf::new();
    let mut has_normal = false;
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(name) => {
                normalized.push(name);
                has_normal = true;
            }
            // `.` 无害，直接丢弃。
            Component::CurDir => {}
            Component::ParentDir => return Err(PathViolation::ParentSegment),
            Component::RootDir | Component::Prefix(_) => return Err(PathViolation::RootOrPrefix),
        }
    }

    if !has_normal {
        // 形如 `./` 或 `.` 的输入没有实际目标。
        return Err(PathViolation::Empty);
    }
    Ok(normalized)
}

/// 真实层校验：把相对路径拼到工作区根目录，并确认结果仍在根目录内。
///
/// 关键点：目标文件可能还不存在（下载前的落盘路径），
/// 所以先向上找到“第一个已存在的祖先”做 canonicalize，
/// 再把剩余段拼回去，避免把不存在的路径误判成越界。
pub fn assert_within_workspace(root: &Path, relative: &str) -> Result<PathBuf, PathViolation> {
    let relative_path = validate_relative_path(relative)?;
    let canonical_root = root.canonicalize().map_err(|_| PathViolation::WorkspaceUnavailable)?;
    let candidate = canonical_root.join(&relative_path);
    let resolved = resolve_existing_ancestor(&candidate, &canonical_root)?;

    if !resolved.starts_with(&canonical_root) {
        return Err(PathViolation::EscapesWorkspace {
            path: resolved.to_string_lossy().into_owned(),
        });
    }
    Ok(resolved)
}

/// 从环境变量解析工作区根目录。
///
/// **fail-closed**：显式设置但为空、路径不存在、不是目录或无法 canonicalize 时
/// 一律返回 [`PathViolation::WorkspaceUnavailable`]，不会悄悄退回当前目录。
/// 只有完全未设置时才使用进程当前目录，保持 MCP 在默认配置下可用。
pub fn resolve_root_from_env() -> Result<PathBuf, PathViolation> {
    let configured = std::env::var_os(ENV_WORKSPACE_ROOT).map(PathBuf::from);
    let fallback = std::env::current_dir().ok();
    resolve_root(configured.as_deref(), fallback.as_deref())
}

/// 解析根目录候选值的纯函数，便于测试“空值不得回退”的约定。
fn resolve_root(
    configured: Option<&Path>,
    fallback: Option<&Path>,
) -> Result<PathBuf, PathViolation> {
    let candidate = match configured {
        Some(path) if !path.as_os_str().is_empty() => path,
        // 显式空值属于配置错误，即使当前目录可用也不能放行。
        Some(_) => return Err(PathViolation::WorkspaceUnavailable),
        None => fallback.ok_or(PathViolation::WorkspaceUnavailable)?,
    };
    canonical_workspace_root(candidate)
}

/// 把候选路径解析成真实目录；文件、缺失路径或权限不足都按不可用处理。
fn canonical_workspace_root(candidate: &Path) -> Result<PathBuf, PathViolation> {
    let canonical = candidate.canonicalize().map_err(|_| PathViolation::WorkspaceUnavailable)?;
    if !canonical.is_dir() {
        return Err(PathViolation::WorkspaceUnavailable);
    }
    Ok(canonical)
}

/// 找到最近的存在祖先并 canonicalize，再把不存在的尾段拼回去。
///
/// 若目标本身存在，canonicalize 会一并解析符号链接——
/// 这是检测“软链指向工作区外”的唯一可靠办法。
fn resolve_existing_ancestor(
    candidate: &Path,
    canonical_root: &Path,
) -> Result<PathBuf, PathViolation> {
    let mut pending: Vec<OsString> = Vec::new();
    let mut current = candidate.to_path_buf();

    loop {
        match current.canonicalize() {
            Ok(mut resolved) => {
                // 逆序拼回：pending 是自底向上收集的。
                for segment in pending.iter().rev() {
                    resolved.push(segment);
                }
                return Ok(resolved);
            }
            Err(_) => {
                let name = match current.file_name() {
                    Some(name) => name.to_os_string(),
                    None => {
                        return Err(PathViolation::EscapesWorkspace {
                            path: candidate.to_string_lossy().into_owned(),
                        });
                    }
                };
                pending.push(name);
                match current.parent() {
                    Some(parent) if parent.starts_with(canonical_root) => {
                        current = parent.to_path_buf();
                    }
                    _ => {
                        return Err(PathViolation::EscapesWorkspace {
                            path: candidate.to_string_lossy().into_owned(),
                        });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_simple_relative_path() {
        let validated = validate_relative_path("loot/report.txt");
        assert_eq!(validated.ok(), Some(PathBuf::from("loot/report.txt")));
    }

    #[test]
    fn strips_leading_current_dir_segments() {
        let validated = validate_relative_path("./loot//report.txt");
        assert_eq!(validated.ok(), Some(PathBuf::from("loot/report.txt")));
    }

    #[test]
    fn rejects_empty_and_whitespace_only() {
        assert_eq!(validate_relative_path(""), Err(PathViolation::Empty));
        assert_eq!(validate_relative_path("   "), Err(PathViolation::Empty));
        assert_eq!(validate_relative_path("./"), Err(PathViolation::Empty));
    }

    #[test]
    fn rejects_parent_segments_even_when_they_would_stay_inside() {
        assert_eq!(validate_relative_path("../secret"), Err(PathViolation::ParentSegment));
        assert_eq!(validate_relative_path("a/../../b"), Err(PathViolation::ParentSegment));
    }

    #[test]
    fn rejects_absolute_paths() {
        assert_eq!(validate_relative_path("/etc/passwd"), Err(PathViolation::RootOrPrefix));
    }

    #[test]
    fn rejects_backslash_so_windows_style_traversal_cannot_slip_through() {
        assert_eq!(validate_relative_path("loot\\..\\secret"), Err(PathViolation::Backslash));
    }

    #[test]
    fn rejects_nul_bytes() {
        assert_eq!(validate_relative_path("loot/a\0b"), Err(PathViolation::NulByte));
    }

    #[test]
    fn rejects_overlong_paths() {
        let long = "a".repeat(MAX_RELATIVE_PATH_CHARS + 1);
        assert_eq!(
            validate_relative_path(&long),
            Err(PathViolation::TooLong { limit: MAX_RELATIVE_PATH_CHARS })
        );
    }

    #[test]
    fn existing_file_inside_workspace_resolves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("report.txt");
        std::fs::write(&file, b"ok").expect("write");

        let resolved = assert_within_workspace(dir.path(), "report.txt");
        assert_eq!(
            resolved.expect("inside"),
            dir.path().canonicalize().expect("root").join("report.txt")
        );
    }

    #[test]
    fn missing_file_under_existing_directory_is_allowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let resolved = assert_within_workspace(dir.path(), "loot/not-yet-downloaded.bin");
        assert!(resolved.is_ok());
    }

    #[test]
    fn missing_root_reports_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("does-not-exist");
        assert_eq!(
            assert_within_workspace(&missing, "a.txt"),
            Err(PathViolation::WorkspaceUnavailable)
        );
    }

    #[test]
    fn traversal_is_rejected_before_touching_the_filesystem() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            assert_within_workspace(dir.path(), "../outside.txt"),
            Err(PathViolation::ParentSegment)
        );
    }

    #[test]
    fn symlink_pointing_outside_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let link = dir.path().join("link");

        // Windows 上创建符号链接需要开发者模式或管理员权限；
        // 拿不到权限就跳过这条用例，而不是让整个测试套件红掉。
        if !create_dir_symlink(outside.path(), &link) {
            return;
        }

        let resolved = assert_within_workspace(dir.path(), "link/secret.txt");
        assert!(matches!(resolved, Err(PathViolation::EscapesWorkspace { .. })));
    }

    /// 尽力创建目录符号链接；失败返回 false。
    fn create_dir_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).is_ok()
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (target, link);
            false
        }
    }

    #[test]
    fn workspace_root_must_be_an_existing_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let expected = dir.path().canonicalize().expect("canonical root");
        assert_eq!(canonical_workspace_root(dir.path()), Ok(expected));

        let file = dir.path().join("not-a-directory.txt");
        std::fs::write(&file, b"x").expect("write");
        assert_eq!(canonical_workspace_root(&file), Err(PathViolation::WorkspaceUnavailable));
        assert_eq!(
            canonical_workspace_root(&dir.path().join("missing")),
            Err(PathViolation::WorkspaceUnavailable)
        );
    }

    #[test]
    fn empty_configured_root_never_falls_back_to_current_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            resolve_root(Some(Path::new("")), Some(dir.path())),
            Err(PathViolation::WorkspaceUnavailable)
        );
    }

    #[test]
    fn unset_root_uses_fallback_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let expected = dir.path().canonicalize().expect("canonical root");
        assert_eq!(resolve_root(None, Some(dir.path())), Ok(expected));
    }

    #[test]
    fn violation_codes_are_stable() {
        assert_eq!(PathViolation::Empty.code(), "PATH_INVALID");
        assert_eq!(PathViolation::EscapesWorkspace { path: "x".to_string() }.code(), "PATH_ESCAPE");
        assert_eq!(PathViolation::WorkspaceUnavailable.code(), "WORKSPACE_UNAVAILABLE");
    }
}
