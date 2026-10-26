//! 工作区文件收集：按 glob 模式在受限范围内枚举文件。
//!
//! 借鉴 claw-code 的 `rust/crates/claw-analog/src/lib.rs`
//! （`glob_workspace_collect` L1697、`assert_safe_glob_pattern`）：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 与上游的差异（都是刻意的）：
//! - 不引入 `globset` / `ignore` 依赖，自己实现段级匹配。理由：这两个 crate
//!   会带进 walkdir + 正则引擎，而本模块只需要 `*`、`?`、`[...]`、`**` 四种语法；
//! - **不解析 `.gitignore`**。上游用 `ignore` 做完整实现，但 gitignore 语义复杂
//!   （取反、目录作用域、嵌套文件），抄一半比不抄更危险。这里只跳过固定目录
//!   （`target`、`node_modules` 等），并在文档里写明这个限制；
//! - 不跟随符号链接（与上游一致）：链接目录一旦跟进去，`max_depth` 就挡不住
//!   环，实际遍历会失控。
//!
//! 使用方式：先 [`validate_pattern`] 校验，再 [`collect_files`]。返回的路径
//! 一律是相对工作区的 `/` 分隔形式，不含 `..`，也不会越出根目录。

use std::path::{Component, Path};

use thiserror::Error;

/// 默认最大遍历深度（相对根目录的目录层数）。
pub const DEFAULT_MAX_DEPTH: usize = 32;
/// 默认最多返回的文件数。
pub const DEFAULT_MAX_PATHS: usize = 500;
/// 模式字符串最大长度：防止超长模式把匹配变成 CPU 消耗战。
pub const MAX_PATTERN_CHARS: usize = 512;

/// 永远跳过的目录名。
///
/// 这些目录要么是构建产物，要么是不属于源码的第三方依赖；
/// 收集仓库文件时扫进去只会拖慢速度并污染结果。
const SKIPPED_DIRECTORIES: &[&str] =
    &[".git", "target", "node_modules", ".venv", "__pycache__", "dist", "build"];

/// 匹配失败原因。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GlobError {
    /// 模式为空。
    #[error("glob 模式不能为空")]
    EmptyPattern,
    /// 模式过长。
    #[error("glob 模式超过 {limit} 字符")]
    PatternTooLong {
        /// 上限。
        limit: usize,
    },
    /// 模式包含不支持的字符或语法。
    #[error("glob 模式 `{pattern}` 不合法：{reason}")]
    InvalidPattern {
        /// 原始模式。
        pattern: String,
        /// 具体原因。
        reason: String,
    },
    /// 工作区根目录不存在或不是目录。
    #[error("工作区根目录不可用：{path}")]
    WorkspaceUnavailable {
        /// 展示用路径。
        path: String,
    },
}

/// 校验 glob 模式。
///
/// 规则：
/// - 不能为空、不能超过 [`MAX_PATTERN_CHARS`]；
/// - 不能含反斜杠（Windows/POSIX 对分隔符理解不同，直接拒绝最省事）；
/// - 不能是绝对路径，也不能含 `..` 段；
/// - `[` 必须有配对的 `]`。
pub fn validate_pattern(pattern: &str) -> Result<(), GlobError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(GlobError::EmptyPattern);
    }
    if trimmed.chars().count() > MAX_PATTERN_CHARS {
        return Err(GlobError::PatternTooLong { limit: MAX_PATTERN_CHARS });
    }
    if trimmed.contains('\\') {
        return Err(GlobError::InvalidPattern {
            pattern: trimmed.to_string(),
            reason: "不支持反斜杠，请使用 / 作为分隔符".to_string(),
        });
    }
    // 用 Path 判断绝对路径与 `..`，比字符串前缀判断更可靠。
    let path = Path::new(trimmed);
    for component in path.components() {
        match component {
            Component::ParentDir => {
                return Err(GlobError::InvalidPattern {
                    pattern: trimmed.to_string(),
                    reason: "不能包含 .. 段".to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(GlobError::InvalidPattern {
                    pattern: trimmed.to_string(),
                    reason: "只接受相对模式".to_string(),
                });
            }
            Component::Normal(_) | Component::CurDir => {}
        }
    }
    // 字符类必须闭合，否则匹配函数只能猜。
    let mut open = false;
    for character in trimmed.chars() {
        match character {
            '[' => {
                if open {
                    return Err(GlobError::InvalidPattern {
                        pattern: trimmed.to_string(),
                        reason: "字符类不能嵌套".to_string(),
                    });
                }
                open = true;
            }
            ']' => {
                if !open {
                    return Err(GlobError::InvalidPattern {
                        pattern: trimmed.to_string(),
                        reason: "出现未配对的 ]".to_string(),
                    });
                }
                open = false;
            }
            _ => {}
        }
    }
    if open {
        return Err(GlobError::InvalidPattern {
            pattern: trimmed.to_string(),
            reason: "字符类缺少闭合的 ]".to_string(),
        });
    }
    Ok(())
}

/// 判断一个 `/` 分隔的相对路径是否匹配 glob 模式。
///
/// 模式按 `/` 切段：`**` 段匹配零到多段，其余段用 [`match_segment`] 匹配。
#[must_use]
pub fn matches(pattern: &str, path: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern.split('/').filter(|part| !part.is_empty()).collect();
    let normalized_path = path.replace('\\', "/");
    let path_segments: Vec<&str> =
        normalized_path.split('/').filter(|part| !part.is_empty() && *part != ".").collect();

    let mut memo = vec![vec![None; path_segments.len() + 1]; pattern_segments.len() + 1];
    match_segments(&pattern_segments, &path_segments, 0, 0, &mut memo)
}

/// 段级匹配的递归主体，带记忆化，避免 `**` 组合爆炸。
fn match_segments(
    pattern: &[&str],
    path: &[&str],
    pattern_index: usize,
    path_index: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(cached) = memo[pattern_index][path_index] {
        return cached;
    }
    let result = if pattern_index == pattern.len() {
        path_index == path.len()
    } else if pattern[pattern_index] == "**" {
        // `**` 匹配零段：直接前进模式；或吃掉一段：路径前进。
        match_segments(pattern, path, pattern_index + 1, path_index, memo)
            || (path_index < path.len()
                && match_segments(pattern, path, pattern_index, path_index + 1, memo))
    } else {
        path_index < path.len()
            && match_segment(pattern[pattern_index], path[path_index])
            && match_segments(pattern, path, pattern_index + 1, path_index + 1, memo)
    };
    memo[pattern_index][path_index] = Some(result);
    result
}

/// 单个路径段的通配匹配：支持 `*`、`?`、`[...]`。
///
/// 用“星号回溯”写法：遇到 `*` 记下位置，失配时让 `*` 多吃一个字符再试。
/// 这是 O(模式长度 × 名称长度) 的经典做法，不会因为多个 `*` 指数爆炸。
#[must_use]
pub fn match_segment(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let mut pattern_index = 0;
    let mut name_index = 0;
    let mut star: Option<usize> = None;
    let mut resume_name_index = 0;

    while name_index < name.len() {
        if pattern_index < pattern.len() {
            match pattern[pattern_index] {
                '*' => {
                    // 记录星号位置，先按“星号匹配空串”继续。
                    star = Some(pattern_index);
                    pattern_index += 1;
                    resume_name_index = name_index;
                    continue;
                }
                '?' => {
                    pattern_index += 1;
                    name_index += 1;
                    continue;
                }
                '[' => {
                    if let Some((matched, next)) =
                        match_character_class(&pattern, pattern_index, name[name_index])
                        && matched
                    {
                        pattern_index = next;
                        name_index += 1;
                        continue;
                    }
                }
                escaped if escaped == name[name_index] => {
                    pattern_index += 1;
                    name_index += 1;
                    continue;
                }
                _ => {}
            }
        }

        // 失配：回退到最近的星号，让它多匹配一个字符。
        if let Some(star_index) = star
            && resume_name_index < name.len()
        {
            resume_name_index += 1;
            name_index = resume_name_index;
            pattern_index = star_index + 1;
            continue;
        }
        return false;
    }

    // 名称吃完了：模式剩下 `*` 才算匹配。
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

/// 匹配 `[...]` 字符类。
///
/// 返回 `(是否命中, 类结束后的模式下标)`；字符类未闭合时返回 `None`
/// （调用方已通过 [`validate_pattern`] 拦截，这里只是兜底）。
fn match_character_class(
    pattern: &[char],
    open_index: usize,
    character: char,
) -> Option<(bool, usize)> {
    let mut index = open_index + 1;
    let negated = matches!(pattern.get(index), Some('!' | '^'));
    if negated {
        index += 1;
    }
    let mut matched = false;
    let mut saw_content = false;
    while index < pattern.len() {
        if pattern[index] == ']' && saw_content {
            return Some((matched != negated, index + 1));
        }
        saw_content = true;
        let start = pattern[index];
        // 区间写法 `a-z`。
        if index + 2 < pattern.len() && pattern[index + 1] == '-' && pattern[index + 2] != ']' {
            let end = pattern[index + 2];
            if start <= character && character <= end {
                matched = true;
            }
            index += 3;
        } else {
            if start == character {
                matched = true;
            }
            index += 1;
        }
    }
    None
}

/// 收集工作区里匹配模式的文件。
///
/// 返回 `(相对路径列表, 是否被 max_paths 截断)`。路径按字典序排序并去重。
///
/// - `max_depth` 是目录层数上限，`0` 按 1 处理（只看根目录下的文件）；
/// - `max_paths` 为 `0` 时直接返回空列表，不算截断；
/// - 不跟随符号链接目录，跳过 [`SKIPPED_DIRECTORIES`]。
pub fn collect_files(
    root: &Path,
    pattern: &str,
    max_depth: usize,
    max_paths: usize,
) -> Result<(Vec<String>, bool), GlobError> {
    validate_pattern(pattern)?;
    if max_paths == 0 {
        return Ok((Vec::new(), false));
    }
    let root = root.canonicalize().map_err(|_| GlobError::WorkspaceUnavailable {
        path: root.to_string_lossy().into_owned(),
    })?;
    if !root.is_dir() {
        return Err(GlobError::WorkspaceUnavailable { path: root.to_string_lossy().into_owned() });
    }

    let depth_limit = max_depth.max(1);
    let mut collected = Vec::new();
    let mut truncated = false;
    walk(&root, &root, 0, depth_limit, pattern, max_paths, &mut collected, &mut truncated);
    collected.sort();
    collected.dedup();
    Ok((collected, truncated))
}

/// 递归遍历。`depth` 以根目录为 0。
#[allow(clippy::too_many_arguments)]
fn walk(
    root: &Path,
    directory: &Path,
    depth: usize,
    depth_limit: usize,
    pattern: &str,
    max_paths: usize,
    collected: &mut Vec<String>,
    truncated: &mut bool,
) {
    if *truncated {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        // 单个目录读不了（权限、被删）时跳过，而不是让整次收集失败。
        return;
    };
    let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
    names.sort_by_key(std::fs::DirEntry::file_name);

    for entry in names {
        let path = entry.path();
        // 用 symlink_metadata：链接本身不是目录就不跟进去。
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let file_name = entry.file_name().to_string_lossy().into_owned();

        if metadata.is_dir() {
            if depth + 1 > depth_limit {
                continue;
            }
            if SKIPPED_DIRECTORIES.contains(&file_name.as_str()) {
                continue;
            }
            walk(root, &path, depth + 1, depth_limit, pattern, max_paths, collected, truncated);
            if *truncated {
                return;
            }
            continue;
        }

        if !metadata.is_file() {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let relative = relative.to_string_lossy().replace('\\', "/");
        if !matches(pattern, &relative) {
            continue;
        }
        collected.push(relative);
        if collected.len() >= max_paths {
            *truncated = true;
            return;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_star_does_not_cross_directories() {
        assert!(matches("*.rs", "main.rs"));
        assert!(!matches("*.rs", "src/main.rs"));
    }

    #[test]
    fn double_star_spans_zero_or_more_directories() {
        assert!(matches("**/*.rs", "main.rs"));
        assert!(matches("**/*.rs", "a/b/c/main.rs"));
        assert!(!matches("**/*.rs", "main.toml"));
    }

    #[test]
    fn double_star_after_a_prefix_works() {
        assert!(matches("src/**/*.rs", "src/main.rs"));
        assert!(matches("src/**/*.rs", "src/a/b/main.rs"));
        assert!(!matches("src/**/*.rs", "lib/main.rs"));
    }

    #[test]
    fn single_double_star_matches_every_path() {
        assert!(matches("**", "a"));
        assert!(matches("**", "a/b/c"));
    }

    #[test]
    fn question_mark_matches_exactly_one_character() {
        assert!(matches("a?.rs", "ab.rs"));
        assert!(!matches("a?.rs", "abc.rs"));
    }

    #[test]
    fn character_classes_and_ranges_are_supported() {
        assert!(matches("file[0-3].txt", "file2.txt"));
        assert!(!matches("file[0-3].txt", "file9.txt"));
        assert!(matches("[abc].md", "b.md"));
        assert!(!matches("[abc].md", "d.md"));
    }

    #[test]
    fn negated_character_class_is_supported() {
        assert!(matches("file[!0-3].txt", "file9.txt"));
        assert!(!matches("file[!0-3].txt", "file1.txt"));
        assert!(matches("file[^0-3].txt", "file9.txt"));
    }

    #[test]
    fn multiple_stars_backtrack_correctly() {
        assert!(matches("a*b*c", "axxbyyc"));
        assert!(!matches("a*b*c", "axxbyy"));
    }

    #[test]
    fn windows_style_separators_in_the_path_are_normalized() {
        assert!(matches("src/*.rs", r"src\main.rs"));
    }

    #[test]
    fn empty_pattern_is_rejected() {
        assert_eq!(validate_pattern("   "), Err(GlobError::EmptyPattern));
    }

    #[test]
    fn overlong_pattern_is_rejected() {
        let pattern = "a".repeat(MAX_PATTERN_CHARS + 1);
        assert!(matches!(validate_pattern(&pattern), Err(GlobError::PatternTooLong { .. })));
    }

    #[test]
    fn backslash_absolute_and_parent_patterns_are_rejected() {
        for pattern in [r"src\*.rs", "/etc/passwd", "../outside/*.rs"] {
            assert!(
                matches!(validate_pattern(pattern), Err(GlobError::InvalidPattern { .. })),
                "{pattern}"
            );
        }
    }

    #[test]
    fn unbalanced_character_classes_are_rejected() {
        for pattern in ["file[0-3.txt", "file0-3].txt", "a[[b].txt"] {
            assert!(
                matches!(validate_pattern(pattern), Err(GlobError::InvalidPattern { .. })),
                "{pattern}"
            );
        }
    }

    #[test]
    fn collect_finds_matching_files_sorted() {
        let directory = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(directory.path().join("src/nested")).expect("mkdir");
        std::fs::write(directory.path().join("b.rs"), "b").expect("write");
        std::fs::write(directory.path().join("a.rs"), "a").expect("write");
        std::fs::write(directory.path().join("src/nested/c.rs"), "c").expect("write");
        std::fs::write(directory.path().join("notes.md"), "md").expect("write");

        let (files, truncated) =
            collect_files(directory.path(), "**/*.rs", DEFAULT_MAX_DEPTH, DEFAULT_MAX_PATHS)
                .expect("collect");

        assert_eq!(files, vec!["a.rs", "b.rs", "src/nested/c.rs"]);
        assert!(!truncated);
    }

    #[test]
    fn collect_skips_build_and_vcs_directories() {
        let directory = tempfile::tempdir().expect("tempdir");
        for skipped in ["target", ".git", "node_modules"] {
            std::fs::create_dir_all(directory.path().join(skipped)).expect("mkdir");
            std::fs::write(directory.path().join(skipped).join("x.rs"), "x").expect("write");
        }
        std::fs::write(directory.path().join("keep.rs"), "keep").expect("write");

        let (files, _) =
            collect_files(directory.path(), "**/*.rs", DEFAULT_MAX_DEPTH, DEFAULT_MAX_PATHS)
                .expect("collect");

        assert_eq!(files, vec!["keep.rs"]);
    }

    #[test]
    fn collect_respects_depth_limit() {
        let directory = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(directory.path().join("one/two")).expect("mkdir");
        std::fs::write(directory.path().join("root.rs"), "r").expect("write");
        std::fs::write(directory.path().join("one/a.rs"), "a").expect("write");
        std::fs::write(directory.path().join("one/two/b.rs"), "b").expect("write");

        let (files, _) =
            collect_files(directory.path(), "**/*.rs", 1, DEFAULT_MAX_PATHS).expect("collect");

        assert_eq!(files, vec!["one/a.rs", "root.rs"]);
    }

    #[test]
    fn collect_reports_truncation_at_the_cap() {
        let directory = tempfile::tempdir().expect("tempdir");
        for name in ["a.rs", "b.rs", "c.rs"] {
            std::fs::write(directory.path().join(name), "x").expect("write");
        }

        let (files, truncated) =
            collect_files(directory.path(), "*.rs", DEFAULT_MAX_DEPTH, 2).expect("collect");

        assert_eq!(files.len(), 2);
        assert!(truncated);
    }

    #[test]
    fn zero_cap_returns_empty_without_truncation() {
        let directory = tempfile::tempdir().expect("tempdir");
        std::fs::write(directory.path().join("a.rs"), "x").expect("write");

        let (files, truncated) =
            collect_files(directory.path(), "*.rs", DEFAULT_MAX_DEPTH, 0).expect("collect");

        assert!(files.is_empty());
        assert!(!truncated);
    }

    #[test]
    fn missing_root_is_reported_as_unavailable() {
        let directory = tempfile::tempdir().expect("tempdir");
        let missing = directory.path().join("nope");
        assert!(matches!(
            collect_files(&missing, "*.rs", DEFAULT_MAX_DEPTH, DEFAULT_MAX_PATHS),
            Err(GlobError::WorkspaceUnavailable { .. })
        ));
    }

    #[test]
    fn a_file_cannot_be_used_as_the_root() {
        let directory = tempfile::tempdir().expect("tempdir");
        let file = directory.path().join("a.rs");
        std::fs::write(&file, "x").expect("write");
        assert!(matches!(
            collect_files(&file, "*.rs", DEFAULT_MAX_DEPTH, DEFAULT_MAX_PATHS),
            Err(GlobError::WorkspaceUnavailable { .. })
        ));
    }

    #[test]
    fn invalid_pattern_is_rejected_before_touching_the_filesystem() {
        let directory = tempfile::tempdir().expect("tempdir");
        assert!(matches!(
            collect_files(directory.path(), "../*.rs", DEFAULT_MAX_DEPTH, DEFAULT_MAX_PATHS),
            Err(GlobError::InvalidPattern { .. })
        ));
    }
}
