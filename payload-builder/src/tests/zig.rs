//! Phantom 交叉编译相关的纯函数测试。
//!
//! 这里只测不依赖真实工具链的分支：目标三元组选择、zig 路径解析优先级。
//! 真正的编译行为由 `build/` 下的集成用例覆盖。

use std::ffi::OsStr;

use super::*;

/// 当前平台下 zig 可执行文件的文件名（Windows 带 .exe，其余不带）。
fn zig_filename() -> &'static str {
    if cfg!(windows) { "zig.exe" } else { "zig" }
}

#[test]
fn phantom_target_uses_gnu_on_linux_host() {
    assert_eq!(phantom_target_triple(true), "x86_64-unknown-linux-gnu");
}

#[test]
fn phantom_target_uses_glibc_zig_on_non_linux_host() {
    // 非 Linux 主机走 zig 交叉链接的 glibc 目标；不能用 musl 静态目标，
    // 否则 dlopen 不可用，X11 截图与屏幕控制全部失效。
    assert_eq!(phantom_target_triple(false), "x86_64-unknown-linux-gnu.2.17");
}

#[test]
fn cargo_artifact_triple_strips_glibc_suffix() {
    // cargo-zigbuild 的 `.2.17` 只作用于链接参数，产物目录不带后缀。
    assert_eq!(cargo_artifact_triple("x86_64-unknown-linux-gnu.2.17"), "x86_64-unknown-linux-gnu");
}

#[test]
fn cargo_artifact_triple_keeps_plain_targets() {
    // 不带 glibc 后缀的目标（含 musl）原样返回，避免误改正常路径。
    assert_eq!(cargo_artifact_triple("x86_64-unknown-linux-musl"), "x86_64-unknown-linux-musl");
    assert_eq!(cargo_artifact_triple("x86_64-unknown-linux-gnu"), "x86_64-unknown-linux-gnu");
}

#[test]
fn resolve_zig_path_prefers_explicit_env_file() {
    let explicit = tempfile::tempdir().expect("explicit dir");
    let explicit_zig = explicit.path().join("zig-custom");
    std::fs::write(&explicit_zig, b"fake").expect("explicit zig");

    let from_path = tempfile::tempdir().expect("path dir");
    std::fs::write(from_path.path().join(zig_filename()), b"fake").expect("path zig");

    let search = OsStr::new(from_path.path().to_str().expect("utf8"));
    let resolved = resolve_zig_path(Some(explicit_zig.as_os_str()), Some(search))
        .expect("explicit env file should win");
    assert_eq!(resolved, explicit_zig);
}

#[test]
fn resolve_zig_path_falls_back_to_path_entries() {
    let empty = tempfile::tempdir().expect("empty dir");
    let with_zig = tempfile::tempdir().expect("zig dir");
    let zig = with_zig.path().join(zig_filename());
    std::fs::write(&zig, b"fake").expect("path zig");

    let search = std::env::join_paths([empty.path(), with_zig.path()]).expect("join paths");
    let resolved =
        resolve_zig_path(None, Some(search.as_os_str())).expect("PATH fallback should find zig");
    assert_eq!(resolved, zig);
}

#[test]
fn resolve_zig_path_returns_none_when_absent() {
    let empty = tempfile::tempdir().expect("empty dir");
    let search = OsStr::new(empty.path().to_str().expect("utf8"));
    assert!(resolve_zig_path(None, Some(search)).is_none());
    assert!(resolve_zig_path(None, None).is_none());
}

#[test]
fn resolve_zig_path_ignores_missing_env_file() {
    let empty = tempfile::tempdir().expect("empty dir");
    let missing = empty.path().join("no-such-zig");
    let search = OsStr::new(empty.path().to_str().expect("utf8"));
    assert!(resolve_zig_path(Some(missing.as_os_str()), Some(search)).is_none());
}

// ── Windows 用户级环境变量后备来源 ──────────────────────────────────────
//
// 回归背景：本机 zig 装在 Python 的 site-packages 里，`ZIG` 也已写进用户级
// 环境变量，但从资源管理器启动的 SmartLink 仍报「未找到 zig」——进程环境块
// 是启动时快照，看不到后来写入的用户变量。下面几个用例锁住注册表兜底的解析。

#[cfg(windows)]
#[test]
fn parse_reg_query_value_reads_value_containing_spaces() {
    // reg query 的真实输出形状：一行键名，一行「变量名 类型 值」。
    let output = "HKEY_CURRENT_USER\\Environment\r\n    ZIG    REG_SZ    C:\\Program Files\\Python315\\Lib\\site-packages\\ziglang\\zig.exe\r\n";
    assert_eq!(
        parse_reg_query_value(output, "ZIG").as_deref(),
        Some("C:\\Program Files\\Python315\\Lib\\site-packages\\ziglang\\zig.exe")
    );
}

#[cfg(windows)]
#[test]
fn parse_reg_query_value_matches_name_case_insensitively() {
    let output = "HKEY_CURRENT_USER\\Environment\r\n    Path    REG_EXPAND_SZ    %USERPROFILE%\\.cargo\\bin\r\n";
    // 变量名大小写不敏感（Windows 规则），且只认名字完全一致的行。
    assert_eq!(
        parse_reg_query_value(output, "PATH").as_deref(),
        Some("%USERPROFILE%\\.cargo\\bin")
    );
    assert!(parse_reg_query_value(output, "ZIG").is_none());
}

#[cfg(windows)]
#[test]
fn parse_reg_query_value_ignores_lines_without_reg_type() {
    // 只有键名行、没有值行时不能误把自己当成匹配。
    assert!(parse_reg_query_value("HKEY_CURRENT_USER\\Environment\r\n", "ZIG").is_none());
    assert!(parse_reg_query_value("", "ZIG").is_none());
}

#[cfg(windows)]
#[test]
fn expand_windows_percent_vars_keeps_unknown_vars_verbatim() {
    // 普通路径原样返回；未知变量与落单的 % 都不改，避免把路径越改越错。
    assert_eq!(expand_windows_percent_vars("C:\\zig\\zig.exe"), "C:\\zig\\zig.exe");
    assert_eq!(
        expand_windows_percent_vars("%__NO_SUCH_VAR_ZZ__%\\zig.exe"),
        "%__NO_SUCH_VAR_ZZ__%\\zig.exe"
    );
    assert_eq!(expand_windows_percent_vars("50% done"), "50% done");
}

#[cfg(windows)]
#[test]
fn expand_windows_percent_vars_expands_known_variable() {
    // SystemRoot 在任何 Windows 进程里都存在，用它验证展开逻辑，
    // 不去改动进程级环境变量（并行测试会互相污染）。
    let expanded = expand_windows_percent_vars("%SystemRoot%\\zig.exe");
    assert!(!expanded.contains('%'), "展开后不应残留 %: {expanded}");
    assert!(expanded.ends_with("\\zig.exe"), "应保留尾部的可执行文件名: {expanded}");
}
